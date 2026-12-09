"""Process-wide shared state: real stdio handles, default log formats, worker file set."""

from __future__ import annotations

import os
import sys
from collections import namedtuple


# Keep real stdio handles for uncaptured output, capfd, and interactive pdb/breakpoint().
_REAL_STDIN = sys.stdin
_REAL_STDOUT = sys.stdout
_REAL_STDERR = sys.stderr

_DEFAULT_LOG_FORMAT = "%(levelname)-8s %(name)s:%(filename)s:%(lineno)d %(message)s"
_DEFAULT_LOG_DATE_FORMAT = "%H:%M:%S"

CaptureResult = namedtuple("CaptureResult", ["out", "err"])

# The materialized worker: `<root>/kyto_worker_entry.py` plus the `<root>/kyto_worker/` package.
# Frames and coverage from any of these files are worker internals and stay hidden.
_WORKER_PKG_DIR = os.path.dirname(os.path.realpath(__file__))
_WORKER_ROOT_DIR = os.path.dirname(_WORKER_PKG_DIR)
_WORKER_FILES = frozenset(
    os.path.realpath(p)
    for p in [os.path.join(_WORKER_PKG_DIR, n) for n in os.listdir(_WORKER_PKG_DIR) if n.endswith(".py")]
    + [os.path.join(_WORKER_ROOT_DIR, "kyto_worker_entry.py")]
)
