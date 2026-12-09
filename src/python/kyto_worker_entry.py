"""Kyto worker entry script: loads the `kyto_worker` package next to this file and runs it."""

import os
import sys

_KYTO_WORKER_ROOT = os.path.dirname(os.path.realpath(__file__))

# Import every worker module while this directory is on sys.path; they stay in sys.modules after
# the directory is dropped from sys.path (so it can't shadow user modules).
sys.path.insert(0, _KYTO_WORKER_ROOT)
import kyto_worker.main  # noqa: E402

if __name__ == "__main__":
    kyto_worker.main.main()  # main() drops this directory from sys.path
else:
    # Re-run as `__mp_main__` in multiprocessing spawn/forkserver children: define the worker
    # modules (as the old single-file worker did) but keep the sys.path the parent passed down.
    sys.path[:] = [p for p in sys.path if not p or os.path.realpath(p) != _KYTO_WORKER_ROOT]
