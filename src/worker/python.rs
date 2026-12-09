//! Python interpreter discovery (explicit path, venvs, PATH) for macOS, Linux and Windows.

use anyhow::{Result, bail};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PythonSource {
    Explicit,
    ActiveVenv,
    LocalVenv,
    SiblingVenv,
    SystemPath,
}

#[derive(Debug, Clone)]
pub struct ResolvedPython {
    pub path: PathBuf,
    pub source: PythonSource,
}

impl ResolvedPython {
    pub fn is_explicit_or_venv(&self) -> bool {
        !matches!(self.source, PythonSource::SystemPath)
    }
}

/// Resolve the Python interpreter to use for test worker processes (macOS, Linux, Windows).
pub fn resolve_python_executable(explicit: Option<&Path>, rootdir: &Path) -> Result<PathBuf> {
    resolve_python(explicit, rootdir).map(|r| r.path)
}

/// Check whether `path` refers to an existing executable file (also checking `.exe` on Windows
/// when no extension was provided).
fn existing_executable_file(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    #[cfg(windows)]
    if path.extension().is_none() {
        let with_exe = path.with_extension("exe");
        if with_exe.is_file() {
            return Some(with_exe);
        }
    }
    None
}

/// Convert `path` into an absolute path rooted at `base` (when relative), canonicalizing the
/// parent directory so `.` / `..` / parent symlinks are normalized without dereferencing the
/// executable filename itself. Preserving the executable symlink is essential for Python virtual
/// environments (PEP 405), where `.venv/bin/python` is a symlink to the base interpreter and
/// Python locates `pyvenv.cfg` relative to `argv[0]`.
fn absolutize_executable(base: &Path, path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    if let (Some(parent), Some(file_name)) = (joined.parent(), joined.file_name()) {
        if !parent.as_os_str().is_empty() {
            if let Ok(canon_parent) = fs::canonicalize(parent) {
                return canon_parent.join(file_name);
            }
        }
    }
    joined
}

/// Resolve the Python interpreter along with how it was discovered.
pub fn resolve_python(explicit: Option<&Path>, rootdir: &Path) -> Result<ResolvedPython> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    resolve_python_with_cwd(explicit, rootdir, &cwd)
}

fn resolve_python_with_cwd(
    explicit: Option<&Path>,
    rootdir: &Path,
    cwd: &Path,
) -> Result<ResolvedPython> {
    if let Some(p) = explicit {
        if p.is_absolute() {
            if let Some(found) = existing_executable_file(p) {
                return Ok(ResolvedPython {
                    path: found,
                    source: PythonSource::Explicit,
                });
            }
            bail!("specified Python interpreter not found: {}", p.display());
        }

        let has_path_component = p.components().count() > 1
            || p.parent()
                .is_some_and(|parent| !parent.as_os_str().is_empty());

        // Resolve relative `--python` paths (e.g. `.venv/bin/python`, `./myvenv/bin/python`)
        // against invocation CWD so spawning workers with `.current_dir(rootdir)` works even
        // when `-c <other_dir>` changes `rootdir`.
        if let Some(found) = existing_executable_file(&cwd.join(p)) {
            return Ok(ResolvedPython {
                path: absolutize_executable(cwd, &found),
                source: PythonSource::Explicit,
            });
        }

        if has_path_component {
            if let Some(found) = existing_executable_file(&rootdir.join(p)) {
                return Ok(ResolvedPython {
                    path: absolutize_executable(rootdir, &found),
                    source: PythonSource::Explicit,
                });
            }
            bail!("specified Python interpreter not found: {}", p.display());
        }

        // Bare command name (e.g. `python3`, `python3.13`): look up on PATH, then `rootdir` fallback.
        if let Some(found) = find_in_path(p) {
            let resolved = if found.is_absolute() {
                found
            } else {
                absolutize_executable(cwd, &found)
            };
            return Ok(ResolvedPython {
                path: resolved,
                source: PythonSource::Explicit,
            });
        }
        if let Some(found) = existing_executable_file(&rootdir.join(p)) {
            return Ok(ResolvedPython {
                path: absolutize_executable(rootdir, &found),
                source: PythonSource::Explicit,
            });
        }
        bail!("specified Python interpreter not found: {}", p.display());
    }

    let venv_candidates: &[&str] = if cfg!(windows) {
        &["Scripts/python.exe", "Scripts/python3.exe", "bin/python"]
    } else {
        &["bin/python", "bin/python3", "Scripts/python.exe"]
    };

    // 1. Active virtual environment ($VIRTUAL_ENV)
    if let Ok(venv) = std::env::var("VIRTUAL_ENV") {
        for cand in venv_candidates {
            let p = PathBuf::from(&venv).join(cand);
            if p.is_file() {
                let resolved = if p.is_absolute() {
                    p
                } else {
                    absolutize_executable(cwd, &p)
                };
                return Ok(ResolvedPython {
                    path: resolved,
                    source: PythonSource::ActiveVenv,
                });
            }
        }
    }

    // 2. Local .venv / venv walking up from rootdir
    let abs_root = if rootdir.is_absolute() {
        rootdir.to_path_buf()
    } else {
        cwd.join(rootdir)
    };
    let mut cur = Some(abs_root.as_path());
    while let Some(dir) = cur {
        for venv_name in [".venv", "venv"] {
            for cand in venv_candidates {
                let p = dir.join(venv_name).join(cand);
                if p.is_file() {
                    return Ok(ResolvedPython {
                        path: absolutize_executable(cwd, &p),
                        source: PythonSource::LocalVenv,
                    });
                }
            }
        }
        cur = dir.parent();
    }

    // 3. Virtualenv that `kyto` itself is installed into (sibling python next to `kyto` binary)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin_dir) = exe.parent() {
            let is_venv = bin_dir
                .parent()
                .map(|p| p.join("pyvenv.cfg").is_file())
                .unwrap_or(false);
            if is_venv {
                let sibling_names: &[&str] = if cfg!(windows) {
                    &["python.exe", "python3.exe"]
                } else {
                    &["python", "python3"]
                };
                for name in sibling_names {
                    let p = bin_dir.join(name);
                    if p.is_file() {
                        return Ok(ResolvedPython {
                            path: p,
                            source: PythonSource::SiblingVenv,
                        });
                    }
                }
            }
        }
    }

    // 4. System python in PATH
    let path_names: &[&str] = if cfg!(windows) {
        &["python.exe", "python3.exe", "py.exe", "python"]
    } else {
        &["python3", "python"]
    };
    for name in path_names {
        if let Some(found) = find_in_path(Path::new(name)) {
            let resolved = if found.is_absolute() {
                found
            } else {
                absolutize_executable(cwd, &found)
            };
            return Ok(ResolvedPython {
                path: resolved,
                source: PythonSource::SystemPath,
            });
        }
    }

    bail!("could not locate a Python interpreter (pass --python <path>)")
}

pub fn find_in_path(cmd: &Path) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(cmd);
        if cand.is_file() {
            return Some(cand);
        }
        #[cfg(windows)]
        if cand.extension().is_none() {
            let with_exe = cand.with_extension("exe");
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_python_against_cwd_when_rootdir_differs() {
        let cwd_dir = tempfile::TempDir::new().unwrap();
        let other_rootdir = tempfile::TempDir::new().unwrap();

        let bin_dir = cwd_dir.path().join(".venv").join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let py_file = bin_dir.join("python");
        fs::write(&py_file, "").unwrap();

        let expected = fs::canonicalize(&bin_dir).unwrap().join("python");

        let resolved = resolve_python_with_cwd(
            Some(Path::new(".venv/bin/python")),
            other_rootdir.path(),
            cwd_dir.path(),
        )
        .unwrap();
        assert_eq!(resolved.source, PythonSource::Explicit);
        assert!(resolved.path.is_absolute());
        assert_eq!(resolved.path, expected);

        // Leading `./` is also normalized cleanly against CWD
        let resolved_dot = resolve_python_with_cwd(
            Some(Path::new("./.venv/bin/python")),
            other_rootdir.path(),
            cwd_dir.path(),
        )
        .unwrap();
        assert_eq!(resolved_dot.source, PythonSource::Explicit);
        assert!(resolved_dot.path.is_absolute());
        assert_eq!(resolved_dot.path, expected);
    }

    #[test]
    fn resolves_relative_python_falling_back_to_rootdir() {
        let cwd_dir = tempfile::TempDir::new().unwrap();
        let rootdir = tempfile::TempDir::new().unwrap();

        let bin_dir = rootdir.path().join("venv").join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::write(bin_dir.join("python"), "").unwrap();

        let expected = fs::canonicalize(&bin_dir).unwrap().join("python");

        let resolved = resolve_python_with_cwd(
            Some(Path::new("venv/bin/python")),
            rootdir.path(),
            cwd_dir.path(),
        )
        .unwrap();
        assert_eq!(resolved.source, PythonSource::Explicit);
        assert!(resolved.path.is_absolute());
        assert_eq!(resolved.path, expected);
    }

    #[test]
    fn keeps_absolute_python_as_is_and_handles_local_file_and_missing() {
        let cwd_dir = tempfile::TempDir::new().unwrap();
        let other_rootdir = tempfile::TempDir::new().unwrap();

        let local_py = cwd_dir.path().join("custom_py");
        fs::write(&local_py, "").unwrap();

        // Absolute path stays as-is
        let abs_res =
            resolve_python_with_cwd(Some(&local_py), other_rootdir.path(), cwd_dir.path()).unwrap();
        assert_eq!(abs_res.source, PythonSource::Explicit);
        assert_eq!(abs_res.path, local_py);

        // Bare filename present in CWD resolves to absolute path in CWD
        let bare_res = resolve_python_with_cwd(
            Some(Path::new("custom_py")),
            other_rootdir.path(),
            cwd_dir.path(),
        )
        .unwrap();
        assert_eq!(bare_res.source, PythonSource::Explicit);
        assert!(bare_res.path.is_absolute());
        assert_eq!(
            bare_res.path,
            fs::canonicalize(cwd_dir.path()).unwrap().join("custom_py")
        );

        // Directory with matching name is NOT treated as an executable
        fs::create_dir_all(cwd_dir.path().join("dir_not_python")).unwrap();
        let dir_err = resolve_python_with_cwd(
            Some(Path::new("dir_not_python")),
            other_rootdir.path(),
            cwd_dir.path(),
        );
        assert!(dir_err.is_err());

        // Missing relative path errors cleanly
        let missing = resolve_python_with_cwd(
            Some(Path::new("missing_venv/bin/python")),
            other_rootdir.path(),
            cwd_dir.path(),
        );
        assert!(missing.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn preserves_venv_python_symlink_when_resolving_relative_path() {
        let base_dir = tempfile::TempDir::new().unwrap();
        let cwd_dir = tempfile::TempDir::new().unwrap();
        let other_rootdir = tempfile::TempDir::new().unwrap();

        let real_py = base_dir.path().join("real_python3");
        fs::write(&real_py, "").unwrap();

        let venv_bin = cwd_dir.path().join(".venv").join("bin");
        fs::create_dir_all(&venv_bin).unwrap();
        let venv_py = venv_bin.join("python");
        std::os::unix::fs::symlink(&real_py, &venv_py).unwrap();

        let resolved = resolve_python_with_cwd(
            Some(Path::new(".venv/bin/python")),
            other_rootdir.path(),
            cwd_dir.path(),
        )
        .unwrap();
        let expected = fs::canonicalize(&venv_bin).unwrap().join("python");
        assert!(resolved.path.is_absolute());
        assert_eq!(resolved.path, expected);
        assert_ne!(resolved.path, fs::canonicalize(&real_py).unwrap());
    }
}
