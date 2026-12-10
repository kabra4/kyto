//! Native doctest parity: `--doctest-modules`, `--doctest-glob`, `doctest_optionflags`,
//! `doctest_encoding`, `doctest_namespace`, `getfixture`, failure reporting, and `--verify`.

use std::fs;
use std::process::Command;

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

#[test]
fn doctest_modules_packages_coexistence_exclusions_and_selectors() {
    let tmp = temp_dir();
    let root = tmp.path();

    fs::create_dir_all(root.join("pkg/sub")).unwrap();
    fs::write(
        root.join("pkg/__init__.py"),
        r#""""Package docstring.
>>> 1 + 1
2
"""
"#,
    )
    .unwrap();
    fs::write(
        root.join("pkg/math_utils.py"),
        r#""""Module docstring.
>>> add(2, 3)
5
"""

import functools

def add(a, b):
    """
    >>> add(10, 5)
    15
    """
    return a + b

class Calc:
    """
    >>> Calc(3).val
    3
    """
    def __init__(self, x):
        self._x = x

    @property
    def val(self):
        """
        >>> Calc(4).val
        4
        """
        return self._x

    @functools.cached_property
    def doubled(self):
        """
        >>> Calc(7).doubled
        14
        """
        return self._x * 2

    def times(self, n):
        """
        >>> Calc(3).times(4)
        12
        """
        return self._x * n
"#,
    )
    .unwrap();
    fs::write(root.join("pkg/sub/__init__.py"), "").unwrap();
    fs::write(
        root.join("pkg/sub/helper.py"),
        r#"def greet(name):
    """
    >>> greet("kyto")
    'hello kyto'
    """
    return f"hello {name}"
"#,
    )
    .unwrap();
    // Both doctests AND regular tests in the same test_*.py file
    fs::write(
        root.join("test_mixed.py"),
        r#"def square(n):
    """
    >>> square(5)
    25
    """
    return n * n

def test_regular():
    assert square(3) == 9
"#,
    )
    .unwrap();
    // conftest.py doctest
    fs::write(
        root.join("conftest.py"),
        r#""""Conftest doctest.
>>> 6 * 7
42
"""
"#,
    )
    .unwrap();
    // setup.py (with setuptools) and __main__.py must be excluded by --doctest-modules
    fs::write(
        root.join("setup.py"),
        "import setuptools\n\"\"\"\n>>> 1 + 1\n999\n\"\"\"\n",
    )
    .unwrap();
    fs::write(
        root.join("__main__.py"),
        "raise RuntimeError('should never be imported')\n",
    )
    .unwrap();

    // 1. Collect-only shows exact pytest-compatible nodeids
    let co = Command::new(kyto_bin())
        .args([
            "--doctest-modules",
            "--collect-only",
            "-q",
            "--no-cache",
            "--color=no",
        ])
        .arg(root)
        .output()
        .unwrap();
    let sco = String::from_utf8_lossy(&co.stdout);
    let eco = String::from_utf8_lossy(&co.stderr);
    assert!(co.status.success(), "STDOUT:\n{sco}\nSTDERR:\n{eco}");
    for expected in [
        "conftest.py::conftest",
        "pkg/__init__.py::pkg",
        "pkg/math_utils.py::pkg.math_utils",
        "pkg/math_utils.py::pkg.math_utils.Calc",
        "pkg/math_utils.py::pkg.math_utils.Calc.doubled",
        "pkg/math_utils.py::pkg.math_utils.Calc.times",
        "pkg/math_utils.py::pkg.math_utils.Calc.val",
        "pkg/math_utils.py::pkg.math_utils.add",
        "pkg/sub/helper.py::pkg.sub.helper.greet",
        "test_mixed.py::test_mixed.square",
        "test_mixed.py::test_regular",
    ] {
        assert!(sco.contains(expected), "missing {expected} in:\n{sco}");
    }
    assert!(
        !sco.contains("setup.py"),
        "setup.py should be excluded:\n{sco}"
    );
    assert!(
        !sco.contains("__main__.py"),
        "__main__.py should be excluded:\n{sco}"
    );

    // 2. Full native run passes all 11 items without fallback
    let run = Command::new(kyto_bin())
        .args(["--doctest-modules", "-v", "--no-cache", "--color=no"])
        .arg(root)
        .output()
        .unwrap();
    let srun = String::from_utf8_lossy(&run.stdout);
    let erun = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "STDOUT:\n{srun}\nSTDERR:\n{erun}");
    assert!(!erun.contains("falling back"), "STDERR:\n{erun}");
    assert!(srun.contains("11 passed"), "STDOUT:\n{srun}");

    // 3. Explicit nodeid selector on a single doctest inside mixed test file & library module
    let sel = Command::new(kyto_bin())
        .args([
            "--doctest-modules",
            "-v",
            "--no-cache",
            "--color=no",
            &format!(
                "{}::pkg.math_utils.add",
                root.join("pkg/math_utils.py").display()
            ),
            &format!(
                "{}::test_mixed.square",
                root.join("test_mixed.py").display()
            ),
        ])
        .output()
        .unwrap();
    let ssel = String::from_utf8_lossy(&sel.stdout);
    let esel = String::from_utf8_lossy(&sel.stderr);
    assert!(sel.status.success(), "STDOUT:\n{ssel}\nSTDERR:\n{esel}");
    assert!(ssel.contains("2 passed"), "STDOUT:\n{ssel}");
    assert!(!ssel.contains("test_regular"), "STDOUT:\n{ssel}");

    // 4. Keyword `-k` and `--deselect` work on doctests
    let kw = Command::new(kyto_bin())
        .args([
            "--doctest-modules",
            "-k",
            "square or greet",
            "--deselect",
            "pkg/sub/helper.py::pkg.sub.helper.greet",
            "--no-cache",
            "--color=no",
        ])
        .arg(root)
        .output()
        .unwrap();
    let skw = String::from_utf8_lossy(&kw.stdout);
    assert!(kw.status.success(), "STDOUT:\n{skw}");
    assert!(skw.contains("1 passed"), "STDOUT:\n{skw}");
}

#[test]
fn doctest_textfiles_globs_explicit_targets_encoding_and_disable() {
    let tmp = temp_dir();
    let root = tmp.path();

    fs::create_dir_all(root.join("docs")).unwrap();
    // Default pattern `test*.txt` runs even WITHOUT --doctest-modules
    fs::write(root.join("test_default.txt"), "Intro\n>>> 2 + 2\n4\n").unwrap();
    // Empty textfile produces 0 tests
    fs::write(root.join("test_empty.txt"), "No examples here.\n").unwrap();
    // Non-default .rst and .md files
    fs::write(root.join("docs/guide.rst"), "Guide\n>>> 3 * 5\n15\n").unwrap();
    fs::write(root.join("README.md"), "```python\n>>> 10 - 3\n7\n\n```\n").unwrap();
    // Latin-1 encoded doctest file
    fs::write(
        root.join("test_latin1.rst"),
        b"Caf\xe9\n>>> len('caf\xe9')\n4\n",
    )
    .unwrap();

    // 1. Default run collects `test*.txt` automatically
    let def_out = Command::new(kyto_bin())
        .args(["-v", "--no-cache", "--color=no"])
        .arg(root)
        .output()
        .unwrap();
    let sdef = String::from_utf8_lossy(&def_out.stdout);
    let edef = String::from_utf8_lossy(&def_out.stderr);
    assert!(def_out.status.success(), "STDOUT:\n{sdef}\nSTDERR:\n{edef}");
    assert!(
        sdef.contains("test_default.txt::test_default.txt"),
        "STDOUT:\n{sdef}"
    );
    assert!(sdef.contains("1 passed"), "STDOUT:\n{sdef}");

    // 2. Empty textfile returns exit code 5 (no tests collected)
    let empty_out = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no"])
        .arg(root.join("test_empty.txt"))
        .output()
        .unwrap();
    assert_eq!(empty_out.status.code(), Some(5));

    // 3. Explicit .rst target runs even without --doctest-glob
    let rst_out = Command::new(kyto_bin())
        .args(["-v", "--no-cache", "--color=no"])
        .arg(root.join("docs/guide.rst"))
        .output()
        .unwrap();
    let srst = String::from_utf8_lossy(&rst_out.stdout);
    assert!(rst_out.status.success(), "STDOUT:\n{srst}");
    assert!(srst.contains("guide.rst::guide.rst"), "STDOUT:\n{srst}");
    assert!(srst.contains("1 passed"), "STDOUT:\n{srst}");

    // 4. Custom `--doctest-glob` replaces default `test*.txt` and supports path + basename globs
    let glob_out = Command::new(kyto_bin())
        .args([
            "--doctest-glob=docs/*.rst",
            "--doctest-glob=*.md",
            "-v",
            "--no-cache",
            "--color=no",
        ])
        .arg(root)
        .output()
        .unwrap();
    let sglob = String::from_utf8_lossy(&glob_out.stdout);
    let eglob = String::from_utf8_lossy(&glob_out.stderr);
    assert!(
        glob_out.status.success(),
        "STDOUT:\n{sglob}\nSTDERR:\n{eglob}"
    );
    assert!(
        sglob.contains("docs/guide.rst::guide.rst"),
        "STDOUT:\n{sglob}"
    );
    assert!(sglob.contains("README.md::README.md"), "STDOUT:\n{sglob}");
    assert!(
        !sglob.contains("test_default.txt"),
        "custom glob should replace default:\n{sglob}"
    );
    assert!(sglob.contains("2 passed"), "STDOUT:\n{sglob}");

    // 5. `doctest_encoding = "latin-1"` in pyproject.toml
    fs::write(
        root.join("pyproject.toml"),
        "[tool.pytest.ini_options]\ndoctest_encoding = \"latin-1\"\n",
    )
    .unwrap();
    let enc_out = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no"])
        .arg(root.join("test_latin1.rst"))
        .output()
        .unwrap();
    let senc = String::from_utf8_lossy(&enc_out.stdout);
    let eenc = String::from_utf8_lossy(&enc_out.stderr);
    assert!(enc_out.status.success(), "STDOUT:\n{senc}\nSTDERR:\n{eenc}");
    assert!(senc.contains("1 passed"), "STDOUT:\n{senc}");

    // 6. `-p no:doctest` disables default `test*.txt` collection completely
    let dis_out = Command::new(kyto_bin())
        .args(["-p", "no:doctest", "--no-cache", "--color=no"])
        .arg(root)
        .output()
        .unwrap();
    assert_eq!(dis_out.status.code(), Some(5));
}

#[test]
fn doctest_namespace_getfixture_teardown_and_fixtures_listing() {
    let tmp = temp_dir();
    let root = tmp.path();
    let log_file = root.join("teardown.log");

    fs::write(
        root.join("conftest.py"),
        format!(
            r#"import pathlib
import pytest

LOG = pathlib.Path({log_path:?})

@pytest.fixture(autouse=True)
def populate_ns(doctest_namespace):
    doctest_namespace["magic"] = 40

@pytest.fixture
def extra_val():
    yield 2
    with LOG.open("a", encoding="utf-8") as fh:
        fh.write("torn_down\n")
"#,
            log_path = log_file.to_string_lossy()
        ),
    )
    .unwrap();
    fs::write(
        root.join("lib_mod.py"),
        r#"def check_ns():
    """
    >>> magic + getfixture("extra_val")
    42
    >>> p = getfixture("tmp_path")
    >>> (p / "hello.txt").write_text("hi")
    2
    >>> (p / "hello.txt").read_text()
    'hi'
    """
    pass
"#,
    )
    .unwrap();
    fs::write(
        root.join("test_doc.txt"),
        "Textfile using namespace and getfixture:\n>>> magic + getfixture('extra_val')\n42\n",
    )
    .unwrap();
    // Regular test can also request doctest_namespace natively without fallback
    fs::write(
        root.join("test_ns_direct.py"),
        "def test_has_ns(doctest_namespace):\n    assert doctest_namespace['magic'] == 40\n",
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["--doctest-modules", "-v", "--no-cache", "--color=no"])
        .arg(root)
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    let eo = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "STDOUT:\n{so}\nSTDERR:\n{eo}");
    assert!(!eo.contains("falling back"), "STDERR:\n{eo}");
    assert!(so.contains("3 passed"), "STDOUT:\n{so}");

    // Both doctests used `extra_val`, so its yield teardown ran twice!
    let log = fs::read_to_string(&log_file).unwrap();
    assert_eq!(log.lines().count(), 2, "expected 2 teardowns, got:\n{log}");

    // `--fixtures` lists `doctest_namespace` as a session-scoped built-in fixture
    let fx = Command::new(kyto_bin())
        .args(["--fixtures", "--no-cache", "--color=no"])
        .arg(root)
        .output()
        .unwrap();
    let sfx = String::from_utf8_lossy(&fx.stdout);
    assert!(fx.status.success(), "STDOUT:\n{sfx}");
    assert!(
        sfx.contains("doctest_namespace [session scope]"),
        "STDOUT:\n{sfx}"
    );
}

#[test]
fn doctest_optionflags_directives_failures_reports_ignore_import_and_parallel() {
    let tmp = temp_dir();
    let root = tmp.path();

    fs::write(
        root.join("pyproject.toml"),
        r#"[tool.pytest.ini_options]
addopts = "--doctest-modules"
doctest_optionflags = ["ELLIPSIS", "NORMALIZE_WHITESPACE", "NUMBER", "ALLOW_UNICODE", "ALLOW_BYTES"]
"#,
    )
    .unwrap();

    fs::write(
        root.join("flags_mod.py"),
        r#"def demo_flags():
    """
    >>> print("hello   world")
    hello world
    >>> print("abc123xyz")
    abc...xyz
    >>> 1.00001
    1.00
    >>> "text"
    u'text'
    >>> b"raw"
    'raw'
    >>> 1 / 0  # doctest: +SKIP
    never
    """
    pass

def all_skipped():
    """
    >>> 1 + 1  # doctest: +SKIP
    999
    """
    pass

def runtime_pytest_skip():
    """
    >>> import pytest
    >>> pytest.skip("skipped inside doctest")
    """
    pass
"#,
    )
    .unwrap();

    fs::write(
        root.join("broken_mod.py"),
        "import definitely_missing_module_kyto_xyz\n",
    )
    .unwrap();

    // 1. Without --doctest-ignore-import-errors, broken_mod.py causes a collection error
    let err_run = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no"])
        .arg(root)
        .output()
        .unwrap();
    assert!(!err_run.status.success());
    let serr = String::from_utf8_lossy(&err_run.stdout);
    assert!(
        serr.contains("broken_mod.py") && serr.contains("error"),
        "STDOUT:\n{serr}"
    );

    // 2. With --doctest-ignore-import-errors, broken_mod.py skips cleanly and flags_mod passes/skips
    let ok_run = Command::new(kyto_bin())
        .args([
            "--doctest-ignore-import-errors",
            "-rs",
            "--no-cache",
            "--color=no",
        ])
        .arg(root)
        .output()
        .unwrap();
    let sok = String::from_utf8_lossy(&ok_run.stdout);
    let eok = String::from_utf8_lossy(&ok_run.stderr);
    assert!(ok_run.status.success(), "STDOUT:\n{sok}\nSTDERR:\n{eok}");
    assert!(
        sok.contains("1 passed") && sok.contains("3 skipped"),
        "STDOUT:\n{sok}"
    );

    // 3. Parallel execution (`-n 2`) with doctests
    let par_run = Command::new(kyto_bin())
        .args([
            "-n",
            "2",
            "--doctest-ignore-import-errors",
            "--no-cache",
            "--color=no",
        ])
        .arg(root)
        .output()
        .unwrap();
    let spar = String::from_utf8_lossy(&par_run.stdout);
    let epar = String::from_utf8_lossy(&par_run.stderr);
    assert!(par_run.status.success(), "STDOUT:\n{spar}\nSTDERR:\n{epar}");
    assert!(
        spar.contains("1 passed") && spar.contains("3 skipped"),
        "STDOUT:\n{spar}"
    );

    // 4. Failure reporting: default stops on first failure; `--doctest-continue-on-failure` reports both;
    //    `--doctest-report=ndiff` / `cdiff` / `none` work; invalid `--doctest-report` returns usage error (4).
    let fail_dir = temp_dir();
    fs::write(
        fail_dir.path().join("fail_mod.py"),
        r#"def two_fails():
    """
    >>> 1 + 1
    3
    >>> 2 + 2
    5
    """
    pass

def boom():
    """
    >>> 1 / 0
    0
    """
    pass
"#,
    )
    .unwrap();

    let f1 = Command::new(kyto_bin())
        .args(["--doctest-modules", "--no-cache", "--color=no"])
        .arg(fail_dir.path())
        .output()
        .unwrap();
    let sf1 = String::from_utf8_lossy(&f1.stdout);
    assert_eq!(f1.status.code(), Some(1), "STDOUT:\n{sf1}");
    assert!(sf1.contains("2 failed"), "STDOUT:\n{sf1}");
    assert!(sf1.contains("DocTestFailure"), "STDOUT:\n{sf1}");
    assert!(sf1.contains("UnexpectedException"), "STDOUT:\n{sf1}");
    assert!(sf1.contains("ZeroDivisionError"), "STDOUT:\n{sf1}");
    // Without --doctest-continue-on-failure, second example (`>>> 2 + 2`) is NOT executed
    assert!(!sf1.contains(">>> 2 + 2"), "STDOUT:\n{sf1}");

    let f2 = Command::new(kyto_bin())
        .args([
            "--doctest-modules",
            "--doctest-continue-on-failure",
            "--doctest-report=ndiff",
            "--no-cache",
            "--color=no",
        ])
        .arg(fail_dir.path().join("fail_mod.py"))
        .output()
        .unwrap();
    let sf2 = String::from_utf8_lossy(&f2.stdout);
    assert_eq!(f2.status.code(), Some(1), "STDOUT:\n{sf2}");
    assert!(
        sf2.contains(">>> 1 + 1") && sf2.contains(">>> 2 + 2"),
        "STDOUT:\n{sf2}"
    );
    assert!(sf2.contains("Differences (ndiff"), "STDOUT:\n{sf2}");

    let bad_rep = Command::new(kyto_bin())
        .args(["--doctest-report=invalid_fmt", "--no-cache"])
        .arg(fail_dir.path())
        .output()
        .unwrap();
    assert_eq!(bad_rep.status.code(), Some(4));
}

#[test]
fn doctest_verify_parity_with_installed_pytest_if_available() {
    let Some(py_exe) = find_pytest_python() else {
        eprintln!("skipping doctest --verify test: no Python interpreter with pytest found");
        return;
    };

    let tmp = temp_dir();
    let root = tmp.path();
    fs::create_dir_all(root.join("pkg")).unwrap();
    fs::create_dir_all(root.join("docs")).unwrap();

    fs::write(
        root.join("pyproject.toml"),
        r#"[tool.pytest.ini_options]
doctest_optionflags = ["ELLIPSIS", "NORMALIZE_WHITESPACE", "NUMBER"]
"#,
    )
    .unwrap();
    fs::write(
        root.join("conftest.py"),
        r#"import pytest

@pytest.fixture(autouse=True)
def add_helpers(doctest_namespace):
    doctest_namespace["offset"] = 10

@pytest.fixture
def factor():
    return 3
"#,
    )
    .unwrap();
    fs::write(
        root.join("pkg/__init__.py"),
        r#""""Package init doctest.
>>> offset + 5
15
"""
"#,
    )
    .unwrap();
    fs::write(
        root.join("pkg/calc.py"),
        r#"def add(a, b):
    """
    >>> add(1, 2)
    3
    >>> add(0.1, 0.2)
    0.30
    """
    return a + b

def broken():
    """
    >>> 2 + 2
    5
    """
    pass

def skipped():
    """
    >>> 1 + 1  # doctest: +SKIP
    999
    """
    pass

def with_fixture():
    """
    >>> getfixture("factor") * offset
    30
    """
    pass
"#,
    )
    .unwrap();
    fs::write(
        root.join("docs/test_guide.txt"),
        "Guide:\n>>> offset * 2\n20\n",
    )
    .unwrap();
    fs::write(
        root.join("test_mixed.py"),
        r#"def helper(x):
    """
    >>> helper(4)
    8
    """
    return x * 2

def test_regular_pass():
    assert helper(5) == 10
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args([
            "--verify",
            "--python",
            &py_exe,
            "--doctest-modules",
            "--no-cache",
            "--color=no",
        ])
        .arg(root)
        .output()
        .unwrap();
    let so = String::from_utf8_lossy(&out.stdout);
    let eo = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "kyto --verify mismatch!\nSTDOUT:\n{so}\nSTDERR:\n{eo}"
    );
    assert!(
        so.contains("Result: all 8 test outcomes match"),
        "STDOUT:\n{so}"
    );
}
