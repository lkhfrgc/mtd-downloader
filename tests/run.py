#!/usr/bin/env python3
"""Run the deterministic local test suite for ``multithread-download``.

The suite is hermetic: every HTTP request is served by
``tests/test_server.py`` on ``127.0.0.1``, so this command never uses the
network.  Real-network checks live in ``tests/e2e_real.py`` and are opt-in.

Usage::

    python tests/run.py            # quiet-ish summary, exit 0/1
    python tests/run.py -v         # verbose unittest output
    python tests/run.py --pattern test_downloader.py
"""

from __future__ import annotations

import argparse
import sys
import time
import unittest
from pathlib import Path

TESTS_DIR = Path(__file__).resolve().parent
PROJECT_DIR = TESTS_DIR.parent
DOWNLOAD_PY = PROJECT_DIR / "scripts" / "download.py"


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description="Run the local (no-network) unittest suite for multithread-download."
    )
    parser.add_argument(
        "-v", "--verbose", action="store_true", help="verbose unittest output"
    )
    parser.add_argument(
        "--pattern",
        default="test_*.py",
        help="unittest discovery pattern (default: test_*.py)",
    )
    args = parser.parse_args(argv)

    if not DOWNLOAD_PY.is_file():
        sys.stderr.write(
            "ERROR: downloader script not found: %s\n"
            "The local suite exercises that script; wait for it to be written "
            "or check the path.\n" % DOWNLOAD_PY
        )
        return 2

    tests_dir = str(TESTS_DIR)
    if tests_dir not in sys.path:
        sys.path.insert(0, tests_dir)
    # Importing the modules from the tests directory keeps the helper imports
    # (``from test_server import ...``) working for every invocation style.
    loader = unittest.TestLoader()
    suite = loader.discover(tests_dir, pattern=args.pattern, top_level_dir=tests_dir)

    sys.stdout.write("Running local multithread-download test suite (no network)\n")
    sys.stdout.write("  tests dir : %s\n" % TESTS_DIR)
    sys.stdout.write("  downloader: %s\n" % DOWNLOAD_PY)
    sys.stdout.flush()

    started = time.monotonic()
    runner = unittest.TextTestRunner(
        stream=sys.stdout, verbosity=2 if args.verbose else 1
    )
    result = runner.run(suite)
    elapsed = time.monotonic() - started

    total = result.testsRun
    skipped = len(result.skipped)
    failures = len(result.failures) + len(result.errors)
    if total == 0:
        sys.stdout.write(
            "\nFAILED in %.1fs: no tests were discovered (pattern %r); "
            "check the tests directory\n" % (elapsed, args.pattern)
        )
        return 1
    sys.stdout.write(
        "\n%s in %.1fs: %d test(s), %d failure(s), %d skipped\n"
        % ("OK" if result.wasSuccessful() else "FAILED", elapsed, total, failures, skipped)
    )
    sys.stdout.flush()
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
