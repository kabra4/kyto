#!/usr/bin/env python3
"""
Apples-to-apples benchmark & parity harness comparing `amerim` (release build) vs `pytest`
using the EXACT same Python interpreter.
"""

from __future__ import annotations

import os
import pathlib
import shutil
import statistics
import subprocess
import sys
import tempfile
import time


def detect_pytest_python() -> str:
    pytest_bin = shutil.which("pytest")
    if not pytest_bin:
        raise RuntimeError("pytest not found in PATH")
    first_line = pathlib.Path(pytest_bin).read_text(errors="ignore").splitlines()[0]
    if first_line.startswith("#!"):
        cand = first_line[2:].strip().split()[0]
        if os.path.isfile(cand):
            return cand
    return sys.executable


def generate_suite(root: pathlib.Path, num_files: int = 100, tests_per_file: int = 20) -> None:
    (root / "pyproject.toml").write_text(
        '[tool.pytest.ini_options]\ntestpaths = ["tests"]\n'
        'markers = ["needle: target marker", "unit: unit test"]\n'
    )
    tests_dir = root / "tests"
    tests_dir.mkdir(parents=True, exist_ok=True)
    (tests_dir / "conftest.py").write_text(
        "import pytest\n\n"
        "@pytest.fixture(scope='module')\n"
        "def base_data():\n"
        "    return {'items': list(range(10)), 'factor': 2}\n"
    )

    for i in range(num_files):
        lines = ["import pytest\n\n"]
        # Add realistic assertions, classes, fixtures, and parametrize
        for j in range(tests_per_file - 6):
            mark = "@pytest.mark.needle\n" if (i < 2 and j == 0) else "@pytest.mark.unit\n"
            lines.append(
                f"{mark}def test_fn_{i}_{j}(base_data):\n"
                f"    val = {i} + {j} * base_data['factor']\n"
                f"    assert val == {i + j * 2}\n"
                f"    assert {j % 10} in base_data['items']\n\n"
            )
        lines.append(
            "@pytest.mark.parametrize('x,y', [(1, 2), (3, 4), (5, 6)])\n"
            f"def test_param_{i}(x, y):\n"
            "    assert x + y > 0\n\n"
        )
        lines.append(
            f"class TestGroup{i}:\n"
            "    def test_one(self):\n"
            "        assert [1, 2, 3] == [1, 2, 3]\n"
            "    def test_two(self):\n"
            "        assert {'a': 1} == {'a': 1}\n"
            "    def test_three(self):\n"
            "        assert isinstance('amerim', str)\n"
        )
        (tests_dir / f"test_mod_{i:03d}.py").write_text("".join(lines))


def generate_io_suite(root: pathlib.Path, num_files: int = 32, tests_per_file: int = 5, sleep_s: float = 0.008) -> None:
    (root / "pyproject.toml").write_text('[tool.pytest.ini_options]\ntestpaths = ["tests"]\n')
    tests_dir = root / "tests"
    tests_dir.mkdir(parents=True, exist_ok=True)
    for i in range(num_files):
        lines = ["import time\n\n"]
        for j in range(tests_per_file):
            lines.append(
                f"def test_work_{i}_{j}():\n"
                f"    time.sleep({sleep_s})\n"
                f"    assert {i} + {j} == {i + j}\n\n"
            )
        (tests_dir / f"test_io_{i:03d}.py").write_text("".join(lines))


def time_cmd(cmd: list[str], cwd: pathlib.Path, runs: int = 3, clean_dirs: list[pathlib.Path] = ()) -> tuple[float, int, str]:
    times = []
    last_rc = 0
    last_out = ""
    for _ in range(runs):
        for d in clean_dirs:
            shutil.rmtree(d, ignore_errors=True)
        t0 = time.perf_counter()
        proc = subprocess.run(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        dt = time.perf_counter() - t0
        times.append(dt)
        last_rc = proc.returncode
        last_out = proc.stdout
    return statistics.median(times), last_rc, last_out


def main() -> None:
    repo_root = pathlib.Path(__file__).resolve().parent.parent
    amerim_bin = repo_root / "target" / "release" / "amerim"
    if not amerim_bin.is_file():
        print("Building release binary...")
        subprocess.run(["cargo", "build", "--release"], cwd=repo_root, check=True)

    py_exe = detect_pytest_python()
    print(f"Benchmarking amerim ({amerim_bin}) vs pytest using Python: {py_exe}")

    with tempfile.TemporaryDirectory(prefix="amerim-bench-") as tmp_str:
        suite = pathlib.Path(tmp_str) / "unit_2000"
        suite.mkdir()
        generate_suite(suite, num_files=100, tests_per_file=20)
        # 100 files * (14 funcs + 3 parametrized + 3 class methods) = 2,000 tests!

        io_suite = pathlib.Path(tmp_str) / "io_160"
        io_suite.mkdir()
        generate_io_suite(io_suite, num_files=32, tests_per_file=5, sleep_s=0.008)

        print("\n--- Parity check on 2,000-test suite ---")
        p_col = subprocess.run(["pytest", "--collect-only", "-q"], cwd=suite, capture_output=True, text=True)
        a_col = subprocess.run([str(amerim_bin), "--python", py_exe, "--collect-only", "-q"], cwd=suite, capture_output=True, text=True)
        p_count = sum(1 for l in p_col.stdout.splitlines() if "::" in l)
        a_count = sum(1 for l in a_col.stdout.splitlines() if "::" in l)
        print(f"Collected count: pytest={p_count}, amerim={a_count} ({'MATCH' if p_count == a_count else 'MISMATCH!'})")

        rows = []

        # 1. Cold collection (2,000 tests across 100 files)
        t_py, rc_py, _ = time_cmd(
            ["pytest", "--collect-only", "-q", "-p", "no:cacheprovider"],
            suite,
            runs=3,
        )
        t_am_cold, rc_am_cold, _ = time_cmd(
            [str(amerim_bin), "--python", py_exe, "--collect-only", "-q", "--no-cache"],
            suite,
            runs=3,
        )
        assert rc_py == 0 and rc_am_cold == 0
        rows.append(("Collect 2,000 tests (100 files, cold)", t_py, t_am_cold))

        # 2. Warm collection (cache primed)
        subprocess.run([str(amerim_bin), "--python", py_exe, "--collect-only", "-q"], cwd=suite, stdout=subprocess.DEVNULL)
        t_am_warm, rc_am_warm, _ = time_cmd(
            [str(amerim_bin), "--python", py_exe, "--collect-only", "-q"],
            suite,
            runs=5,
        )
        assert rc_am_warm == 0
        rows.append(("Collect 2,000 tests (100 files, warm cache)", t_py, t_am_warm))

        # 3. Selective marker run (-m needle -> 2 tests in 2/100 files!)
        t_py_m, rc1, _ = time_cmd(["pytest", "-m", "needle", "-q"], suite, runs=3)
        t_am_m, rc2, _ = time_cmd([str(amerim_bin), "--python", py_exe, "-m", "needle", "-q"], suite, runs=3)
        assert rc1 == 0 and rc2 == 0
        rows.append(("Selective `-m needle` (2 of 2,000 tests)", t_py_m, t_am_m))

        # 4. Run all 2,000 fast tests (sequential -n 1)
        t_py_run, rc1, _ = time_cmd(["pytest", "-q"], suite, runs=3)
        t_am_seq, rc2, _ = time_cmd([str(amerim_bin), "--python", py_exe, "-q"], suite, runs=3)
        assert rc1 == 0 and rc2 == 0
        rows.append(("Run 2,000 fast tests (sequential)", t_py_run, t_am_seq))

        # 5. Run all 2,000 fast tests (parallel -n auto)
        t_am_par, rc2, _ = time_cmd([str(amerim_bin), "--python", py_exe, "-n", "auto", "-q"], suite, runs=3)
        assert rc2 == 0
        rows.append(("Run 2,000 fast tests (`amerim -n auto`)", t_py_run, t_am_par))

        # 6. Run 160 I/O-bound tests (1.28s serial work)
        t_py_io, rc1, _ = time_cmd(["pytest", "-q"], io_suite, runs=2)
        t_am_io, rc2, _ = time_cmd([str(amerim_bin), "--python", py_exe, "-n", "auto", "-q"], io_suite, runs=2)
        assert rc1 == 0 and rc2 == 0
        rows.append(("Run 160 I/O tests (8ms each, `-n auto`)", t_py_io, t_am_io))

        print("\n| Scenario | pytest | amerim | Speedup |")
        print("|---|---:|---:|---:|")
        for label, tp, ta in rows:
            speedup = tp / ta if ta > 0 else float("inf")
            print(f"| {label} | {tp*1000:.1f} ms | {ta*1000:.1f} ms | **{speedup:.1f}x** |")


if __name__ == "__main__":
    main()
