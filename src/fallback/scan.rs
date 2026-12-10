//! Pure-Rust scan of site-packages for installed `pytest11` entry points.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::{InstalledPlugin, PluginScanResult, normalize_plugin_name};
use crate::config::{absolutize, canonicalize_lossy};

/// Fast pure-Rust scan of `python_exe`'s `site-packages`, `.pth` / `.egg-link` dirs,
/// `PYTHONPATH`, and `config.pythonpath` to discover installed `pytest11` entry points
/// without spawning a Python subprocess.
pub fn scan_installed_pytest_plugins(
    python_exe: &Path,
    rootdir: &Path,
    extra_pythonpath: &[String],
    autoload_disabled: bool,
) -> PluginScanResult {
    let site_packages = discover_site_packages(python_exe, rootdir, extra_pythonpath);
    let mut result = PluginScanResult {
        installed: Vec::new(),
        site_packages: site_packages.clone(),
        pytest_detected: false,
    };

    let mut seen_eps: HashSet<(String, String)> = HashSet::new();

    for dir in &site_packages {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for ent in entries.flatten() {
            let fname_os = ent.file_name();
            let fname = fname_os.to_string_lossy();
            let path = ent.path();

            if fname == "pytest" && path.is_dir() {
                result.pytest_detected = true;
                continue;
            }
            if (fname.starts_with("pytest-") || fname.starts_with("pytest_"))
                && fname.ends_with(".dist-info")
            {
                result.pytest_detected = true;
            }

            if autoload_disabled {
                continue;
            }

            let (ep_file, dist_name) = if fname.ends_with(".dist-info") {
                (
                    path.join("entry_points.txt"),
                    dist_name_from_metadata_dir(&fname, ".dist-info"),
                )
            } else if fname.ends_with(".egg-info") {
                (
                    path.join("entry_points.txt"),
                    dist_name_from_metadata_dir(&fname, ".egg-info"),
                )
            } else if fname.ends_with(".egg") && path.is_dir() {
                (
                    path.join("EGG-INFO").join("entry_points.txt"),
                    dist_name_from_metadata_dir(&fname, ".egg"),
                )
            } else {
                continue;
            };

            if !ep_file.is_file() {
                continue;
            }
            let Ok(content) = fs::read_to_string(&ep_file) else {
                continue;
            };
            if !content.contains("pytest11") {
                continue;
            }
            for (ep_name, value) in parse_pytest11_entry_points(&content) {
                let key = (normalize_plugin_name(&ep_name), value.clone());
                if seen_eps.insert(key) {
                    result.installed.push(InstalledPlugin {
                        entry_point: ep_name,
                        value,
                        dist_name: dist_name.clone(),
                    });
                }
            }
        }
    }

    result
}

fn dist_name_from_metadata_dir(dir_name: &str, suffix: &str) -> String {
    let base = dir_name.strip_suffix(suffix).unwrap_or(dir_name);
    let prefix = base.split('-').next().unwrap_or(base);
    normalize_plugin_name(prefix)
}

/// Parse `[pytest11]` entries from a PEP 427/625 `entry_points.txt` file.
pub fn parse_pytest11_entry_points(content: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut in_pytest11 = false;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let section = line[1..line.len() - 1].trim();
            in_pytest11 = section == "pytest11";
            continue;
        }
        if !in_pytest11 {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let name = k.trim();
            let val = v.trim();
            if !name.is_empty() && !val.is_empty() {
                out.push((name.to_string(), val.to_string()));
            }
        }
    }

    out
}

fn discover_site_packages(
    python_exe: &Path,
    rootdir: &Path,
    extra_pythonpath: &[String],
) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    let mut add_dir = |p: PathBuf| {
        if p.is_dir() {
            let canon = canonicalize_lossy(&p);
            if seen.insert(canon.clone()) {
                dirs.push(canon);
            }
        }
    };

    // 1. Explicit PYTHONPATH env var and config.pythonpath
    if let Some(pp) = std::env::var_os("PYTHONPATH") {
        for p in std::env::split_paths(&pp) {
            if !p.as_os_str().is_empty() {
                add_dir(p);
            }
        }
    }
    for pp in extra_pythonpath {
        add_dir(absolutize(rootdir, Path::new(pp)));
    }

    // 2. Check if python_exe belongs to a virtual environment (has `pyvenv.cfg`).
    let venv_root = python_exe
        .parent()
        .and_then(|p| p.parent())
        .filter(|root| root.join("pyvenv.cfg").is_file());

    if let Some(vroot) = venv_root {
        let cfg = parse_pyvenv_cfg(&vroot.join("pyvenv.cfg"));
        add_venv_site_packages(vroot, cfg.version_xy.as_deref(), &mut add_dir);

        if cfg.include_system_site_packages {
            if let Some(ref home) = cfg.home {
                let fake_exe = home.join(if cfg!(windows) {
                    "python.exe"
                } else {
                    "python3"
                });
                add_non_venv_site_packages(&fake_exe, cfg.version_xy.as_deref(), &mut add_dir);
            }
            if let Some(ref xy) = cfg.version_xy {
                add_user_site_packages(xy, &mut add_dir);
            }
        }
    } else {
        let canon_exe = canonicalize_lossy(python_exe);
        let version_xy = extract_python_xy(python_exe).or_else(|| extract_python_xy(&canon_exe));
        add_non_venv_site_packages(python_exe, version_xy.as_deref(), &mut add_dir);
        if canon_exe != python_exe {
            add_non_venv_site_packages(&canon_exe, version_xy.as_deref(), &mut add_dir);
        }
        if let Some(ref xy) = version_xy {
            add_user_site_packages(xy, &mut add_dir);
        }
    }

    // 3. Expand `.pth` and `.egg-link` files (1 level) inside discovered site-packages dirs
    //    so editable installs are also visible.
    drop(add_dir);
    let initial_snapshot = dirs.clone();
    let mut extra_targets: Vec<PathBuf> = Vec::new();
    for sp_dir in &initial_snapshot {
        let Ok(entries) = fs::read_dir(sp_dir) else {
            continue;
        };
        for ent in entries.flatten() {
            let fname_os = ent.file_name();
            let fname = fname_os.to_string_lossy();
            let path = ent.path();
            if fname.ends_with(".pth") && path.is_file() {
                if let Ok(content) = fs::read_to_string(&path) {
                    for line in content.lines() {
                        let trimmed = line.trim();
                        if trimmed.is_empty()
                            || trimmed.starts_with('#')
                            || trimmed.starts_with("import ")
                            || trimmed.starts_with("import\t")
                        {
                            continue;
                        }
                        extra_targets.push(absolutize(sp_dir, Path::new(trimmed)));
                    }
                }
            } else if fname.ends_with(".egg-link") && path.is_file() {
                if let Ok(content) = fs::read_to_string(&path) {
                    if let Some(first_line) =
                        content.lines().map(|l| l.trim()).find(|l| !l.is_empty())
                    {
                        extra_targets.push(absolutize(sp_dir, Path::new(first_line)));
                    }
                }
            }
        }
    }
    for target in extra_targets {
        if target.is_dir() {
            let canon = canonicalize_lossy(&target);
            if seen.insert(canon.clone()) {
                dirs.push(canon);
            }
        }
    }

    dirs
}

#[derive(Default)]
struct PyvenvCfg {
    include_system_site_packages: bool,
    home: Option<PathBuf>,
    version_xy: Option<String>,
}

fn parse_pyvenv_cfg(path: &Path) -> PyvenvCfg {
    let mut cfg = PyvenvCfg::default();
    let Ok(content) = fs::read_to_string(path) else {
        return cfg;
    };
    for line in content.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match key.as_str() {
            "include-system-site-packages" => {
                cfg.include_system_site_packages = val.eq_ignore_ascii_case("true");
            }
            "home" if !val.is_empty() => {
                cfg.home = Some(PathBuf::from(val));
            }
            "version" | "version_info" => {
                if cfg.version_xy.is_none() {
                    let parts: Vec<&str> = val.split('.').collect();
                    if parts.len() >= 2
                        && parts[0].chars().all(|c| c.is_ascii_digit())
                        && parts[1].chars().all(|c| c.is_ascii_digit())
                    {
                        cfg.version_xy = Some(format!("{}.{}", parts[0], parts[1]));
                    }
                }
            }
            _ => {}
        }
    }
    cfg
}

fn add_venv_site_packages(
    vroot: &Path,
    version_xy: Option<&str>,
    add_dir: &mut impl FnMut(PathBuf),
) {
    // Windows layout
    add_dir(vroot.join("Lib").join("site-packages"));

    // Unix layouts: lib/pythonX.Y/site-packages, lib64/pythonX.Y/site-packages
    for lib_name in ["lib", "lib64"] {
        let lib_dir = vroot.join(lib_name);
        if let Some(xy) = version_xy {
            add_dir(lib_dir.join(format!("python{xy}")).join("site-packages"));
        }
        if let Ok(entries) = fs::read_dir(&lib_dir) {
            for ent in entries.flatten() {
                let name = ent.file_name();
                let name_str = name.to_string_lossy();
                if name_str.starts_with("python") {
                    add_dir(ent.path().join("site-packages"));
                }
            }
        }
    }
}

fn add_non_venv_site_packages(
    python_exe: &Path,
    version_xy: Option<&str>,
    add_dir: &mut impl FnMut(PathBuf),
) {
    let mut candidate_prefixes: Vec<PathBuf> = Vec::new();
    if let Some(exe_dir) = python_exe.parent() {
        candidate_prefixes.push(exe_dir.to_path_buf());
        let mut cur = exe_dir.parent();
        for _ in 0..6 {
            let Some(p) = cur else { break };
            // Never inspect filesystem root `/` directly (wait: `/usr` is fine!)
            if p.parent().is_none() {
                break;
            }
            candidate_prefixes.push(p.to_path_buf());
            cur = p.parent();
        }
    }

    for prefix in &candidate_prefixes {
        // Windows `<prefix>/Lib/site-packages`
        add_dir(prefix.join("Lib").join("site-packages"));

        if let Some(xy) = version_xy {
            for lib_name in ["lib", "lib64"] {
                let lib_dir = prefix.join(lib_name);
                add_dir(lib_dir.join(format!("python{xy}")).join("site-packages"));
                add_dir(lib_dir.join(format!("python{xy}")).join("dist-packages"));
            }
            // Debian/Ubuntu system Python
            if prefix == Path::new("/usr") {
                add_dir(PathBuf::from("/usr/lib/python3/dist-packages"));
                add_dir(PathBuf::from(format!(
                    "/usr/local/lib/python{xy}/dist-packages"
                )));
            }
        } else {
            // Only fall back to scanning `<prefix>/lib/python3.*` directly on the immediate prefix
            // (not distant ancestors like `/opt/homebrew` which may hold multiple Python versions).
            if python_exe.parent().and_then(|d| d.parent()) == Some(prefix.as_path()) {
                for lib_name in ["lib", "lib64"] {
                    let lib_dir = prefix.join(lib_name);
                    if let Ok(entries) = fs::read_dir(&lib_dir) {
                        let py_dirs: Vec<PathBuf> = entries
                            .flatten()
                            .filter(|e| e.file_name().to_string_lossy().starts_with("python3."))
                            .map(|e| e.path())
                            .collect();
                        if py_dirs.len() == 1 {
                            add_dir(py_dirs[0].join("site-packages"));
                            add_dir(py_dirs[0].join("dist-packages"));
                        }
                    }
                }
            }
        }
    }
}

fn add_user_site_packages(version_xy: &str, add_dir: &mut impl FnMut(PathBuf)) {
    if std::env::var("PYTHONNOUSERSITE")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
    {
        return;
    }

    if cfg!(windows) {
        let compact = version_xy.replace('.', "");
        if let Some(base) = std::env::var_os("PYTHONUSERBASE") {
            add_dir(
                PathBuf::from(base)
                    .join(format!("Python{compact}"))
                    .join("site-packages"),
            );
        } else if let Some(appdata) = std::env::var_os("APPDATA") {
            add_dir(
                PathBuf::from(appdata)
                    .join("Python")
                    .join(format!("Python{compact}"))
                    .join("site-packages"),
            );
        }
    } else if cfg!(target_os = "macos") {
        if let Some(base) = std::env::var_os("PYTHONUSERBASE") {
            add_dir(
                PathBuf::from(base)
                    .join("lib")
                    .join("python")
                    .join("site-packages"),
            );
        } else if let Some(home) = std::env::var_os("HOME") {
            add_dir(
                PathBuf::from(home)
                    .join("Library")
                    .join("Python")
                    .join(version_xy)
                    .join("lib")
                    .join("python")
                    .join("site-packages"),
            );
        }
    } else if let Some(base) = std::env::var_os("PYTHONUSERBASE") {
        add_dir(
            PathBuf::from(base)
                .join("lib")
                .join(format!("python{version_xy}"))
                .join("site-packages"),
        );
    } else if let Some(home) = std::env::var_os("HOME") {
        add_dir(
            PathBuf::from(home)
                .join(".local")
                .join("lib")
                .join(format!("python{version_xy}"))
                .join("site-packages"),
        );
    }
}

/// Extract Python `MAJOR.MINOR` (e.g. `"3.14"`) from an executable path when present
/// (e.g., `python3.14`, `Versions/3.14`, `python@3.14`, `Python313`).
pub fn extract_python_xy(path: &Path) -> Option<String> {
    // 1. Check filename first (`python3.14`, `python3.13t`, `python3.12.exe`)
    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
        let lower = fname.to_ascii_lowercase();
        let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
        if let Some(rest) = stem.strip_prefix("python") {
            if let Some(xy) = parse_leading_xy(rest) {
                return Some(xy);
            }
        }
    }

    // 2. Check path components (`Versions/3.14`, `python@3.14`, `Python313`, `python3.13`)
    let comps: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    for (idx, comp) in comps.iter().enumerate() {
        if comp == "Versions" {
            if let Some(next) = comps.get(idx + 1) {
                if let Some(xy) = parse_leading_xy(next) {
                    return Some(xy);
                }
            }
        }
        if let Some(rest) = comp.strip_prefix("python@") {
            if let Some(xy) = parse_leading_xy(rest) {
                return Some(xy);
            }
        }
        let lower = comp.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("python") {
            if let Some(xy) = parse_leading_xy(rest) {
                return Some(xy);
            }
            // Windows `Python313` -> `"3.13"`
            if rest.len() >= 2 && rest.starts_with('3') && rest.chars().all(|c| c.is_ascii_digit())
            {
                return Some(format!("3.{}", &rest[1..]));
            }
        }
    }

    None
}

fn parse_leading_xy(s: &str) -> Option<String> {
    let mut parts = s.split('.');
    let major = parts.next()?;
    let minor_raw = parts.next()?;
    let minor: String = minor_raw
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if major == "3" && !minor.is_empty() && major.chars().all(|c| c.is_ascii_digit()) {
        Some(format!("{major}.{minor}"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pytest11_entry_points_accurately() {
        let txt = r#"
[console_scripts]
mycli = mypkg.cli:main

[pytest11]
# comment line
django = pytest_django.plugin
my_custom = mypkg.pytest_plugin:Plugin

[other_group]
foo = bar:baz
"#;
        let eps = parse_pytest11_entry_points(txt);
        assert_eq!(
            eps,
            vec![
                ("django".to_string(), "pytest_django.plugin".to_string()),
                (
                    "my_custom".to_string(),
                    "mypkg.pytest_plugin:Plugin".to_string()
                ),
            ]
        );
    }

    #[test]
    fn extracts_python_xy_versions_across_platforms() {
        assert_eq!(
            extract_python_xy(Path::new("/opt/homebrew/opt/python@3.14/bin/python3.14")),
            Some("3.14".to_string())
        );
        assert_eq!(
            extract_python_xy(Path::new(
                "/opt/homebrew/Cellar/python@3.15/3.15.2/Frameworks/Python.framework/Versions/3.15/bin/python3.15"
            )),
            Some("3.15".to_string())
        );
        assert_eq!(
            extract_python_xy(Path::new("/usr/local/Python313/python.exe")),
            Some("3.13".to_string())
        );
        assert_eq!(extract_python_xy(Path::new("/usr/bin/python3")), None);
    }

    #[test]
    fn scans_synthetic_venv_dist_info_and_pth_editable_plugins() {
        let tmp = tempfile::TempDir::new().unwrap();
        let venv = tmp.path().join(".venv");
        let bin_dir = if cfg!(windows) {
            venv.join("Scripts")
        } else {
            venv.join("bin")
        };
        let sp = if cfg!(windows) {
            venv.join("Lib").join("site-packages")
        } else {
            venv.join("lib").join("python3.13").join("site-packages")
        };
        let editable_src = tmp.path().join("editable_pkg");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&sp).unwrap();
        fs::create_dir_all(&editable_src).unwrap();

        let py_exe = bin_dir.join(if cfg!(windows) {
            "python.exe"
        } else {
            "python"
        });
        fs::write(&py_exe, "").unwrap();
        fs::write(
            venv.join("pyvenv.cfg"),
            "include-system-site-packages = false\nversion = 3.13.1\n",
        )
        .unwrap();

        // Installed pytest package + pytest-django dist-info
        fs::create_dir_all(sp.join("pytest")).unwrap();
        let dj_info = sp.join("pytest_django-4.9.0.dist-info");
        fs::create_dir_all(&dj_info).unwrap();
        fs::write(
            dj_info.join("entry_points.txt"),
            "[pytest11]\ndjango = pytest_django.plugin\n",
        )
        .unwrap();

        // Editable plugin via `.pth` pointing to `editable_pkg/*.egg-info`
        fs::write(
            sp.join("editable.pth"),
            format!("# editable\n{}\n", editable_src.display()),
        )
        .unwrap();
        let ed_info = editable_src.join("acme_plugin.egg-info");
        fs::create_dir_all(&ed_info).unwrap();
        fs::write(
            ed_info.join("entry_points.txt"),
            "[pytest11]\nacme = acme_plugin.hooks\n",
        )
        .unwrap();

        let scan = scan_installed_pytest_plugins(&py_exe, tmp.path(), &[], false);
        assert!(scan.pytest_detected);
        assert!(
            scan.installed
                .iter()
                .any(|p| p.entry_point == "django" && p.dist_name == "pytest-django"),
            "installed: {:?}",
            scan.installed
        );
        assert!(
            scan.installed
                .iter()
                .any(|p| p.entry_point == "acme" && p.dist_name == "acme-plugin"),
            "installed: {:?}",
            scan.installed
        );

        // Autoload disabled skips pytest11 discovery but still detects pytest
        let scan_disabled = scan_installed_pytest_plugins(&py_exe, tmp.path(), &[], true);
        assert!(scan_disabled.pytest_detected);
        assert!(scan_disabled.installed.is_empty());
    }
}
