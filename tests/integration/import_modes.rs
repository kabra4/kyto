//! Import modes, src layout and namespace packages.

use std::fs;
use std::process::Command;

use crate::common::{kyto_bin, temp_dir};

#[test]
fn import_modes_importlib_prepend_append_src_layout_and_namespace_packages() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("pyproject.toml"),
        r#"[tool.pytest.ini_options]
pythonpath = ["src"]
"#,
    )
    .unwrap();

    // PEP 420 namespace package under `src/myns/sub/calc.py` (NO __init__.py!)
    let ns_dir = tmp.path().join("src/myns/sub");
    fs::create_dir_all(&ns_dir).unwrap();
    fs::write(ns_dir.join("calc.py"), "def triple(x): return x * 3\n").unwrap();

    // Two test subdirs WITHOUT `__init__.py` containing identically named `test_dup.py` + `conftest.py`!
    let dir_a = tmp.path().join("tests/a");
    let dir_b = tmp.path().join("tests/b");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();

    fs::write(dir_a.join("helper_local.py"), "TAG = 'from_a'\n").unwrap();
    fs::write(
        dir_a.join("conftest.py"),
        "import pytest\n@pytest.fixture\ndef side(): return 'A'\n",
    )
    .unwrap();
    fs::write(
        dir_a.join("test_dup.py"),
        r#"import os, sys
from myns.sub.calc import triple
from . import helper_local

def test_in_a(side, request):
    assert side == "A"
    assert triple(4) == 12
    assert helper_local.TAG == "from_a"
    assert __name__ == "tests.a.test_dup"
    assert __package__ == "tests.a"
    # In importlib mode, rootdir & tests/a must NOT be injected into sys.path!
    root = os.path.realpath(str(request.config.rootpath))
    assert root not in [os.path.realpath(p) for p in sys.path if p]
"#,
    )
    .unwrap();

    fs::write(
        dir_b.join("conftest.py"),
        "import pytest\n@pytest.fixture\ndef side(): return 'B'\n",
    )
    .unwrap();
    fs::write(
        dir_b.join("test_dup.py"),
        r#"from myns.sub.calc import triple

def test_in_b(side):
    assert side == "B"
    assert triple(5) == 15
    assert __name__ == "tests.b.test_dup"
"#,
    )
    .unwrap();

    // 1. `--import-mode=importlib`: both duplicate-named test modules & namespace packages pass!
    let out_imp = Command::new(kyto_bin())
        .args(["--import-mode=importlib", "-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s_imp = String::from_utf8_lossy(&out_imp.stdout);
    let e_imp = String::from_utf8_lossy(&out_imp.stderr);
    assert!(
        out_imp.status.success(),
        "--import-mode=importlib failed:\nSTDOUT:\n{s_imp}\nSTDERR:\n{e_imp}"
    );
    assert!(s_imp.contains("2 passed"), "stdout:\n{s_imp}");

    // 2. `--import-mode=prepend` (default) on duplicate non-package filenames reports import file mismatch!
    let tmp_dup = temp_dir();
    fs::create_dir_all(tmp_dup.path().join("a")).unwrap();
    fs::create_dir_all(tmp_dup.path().join("b")).unwrap();
    fs::write(
        tmp_dup.path().join("a/test_same.py"),
        "def test_1(): assert True\n",
    )
    .unwrap();
    fs::write(
        tmp_dup.path().join("b/test_same.py"),
        "def test_2(): assert True\n",
    )
    .unwrap();
    let out_prep = Command::new(kyto_bin())
        .args(["--import-mode=prepend", "--color=no", "--no-cache"])
        .arg(tmp_dup.path())
        .output()
        .unwrap();
    assert_eq!(out_prep.status.code(), Some(1));
    let s_prep = String::from_utf8_lossy(&out_prep.stdout);
    assert!(s_prep.contains("import file mismatch"), "stdout:\n{s_prep}");

    // 3. `--import-mode=append` vs `--import-mode=prepend` sys.path precedence test:
    // Put a shadowing `shadowmod.py` both in an external PYTHONPATH dir and in rootdir!
    let tmp_app = temp_dir();
    let ext_site = temp_dir();
    fs::write(
        ext_site.path().join("shadowmod.py"),
        "ORIGIN = 'installed'\n",
    )
    .unwrap();
    fs::write(tmp_app.path().join("shadowmod.py"), "ORIGIN = 'local'\n").unwrap();
    fs::write(
        tmp_app.path().join("test_order.py"),
        r#"import shadowmod
def test_origin_installed():
    assert shadowmod.ORIGIN == "installed"
"#,
    )
    .unwrap();

    // With `--import-mode=append`, PYTHONPATH (`installed`) beats local rootdir!
    let out_app = Command::new(kyto_bin())
        .env("PYTHONPATH", ext_site.path())
        .args(["--import-mode=append", "--color=no", "--no-cache"])
        .arg(tmp_app.path())
        .output()
        .unwrap();
    let s_app = String::from_utf8_lossy(&out_app.stdout);
    assert!(
        out_app.status.success(),
        "--import-mode=append should prefer PYTHONPATH over local dir:\n{s_app}"
    );

    // With `--import-mode=prepend`, local rootdir beats PYTHONPATH (`local` != `installed`)!
    let out_pr = Command::new(kyto_bin())
        .env("PYTHONPATH", ext_site.path())
        .args(["--import-mode=prepend", "--color=no", "--no-cache"])
        .arg(tmp_app.path())
        .output()
        .unwrap();
    assert_eq!(
        out_pr.status.code(),
        Some(1),
        "--import-mode=prepend should prepend local rootdir ahead of PYTHONPATH!"
    );
}
