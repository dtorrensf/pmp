#!/usr/bin/env python3
# Copyright (C) 2026 Diego Torréns Farias
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Check that every dependency is licensed compatibly with AGPL-3.0-or-later.

PMP is distributed under AGPL-3.0-or-later. Linking or redistributing a
dependency whose license forbids that use would make the release illegal, so
this guard reads the SPDX expression of every package in the locked dependency
graph and accepts only permissive licenses and weak copyleft licenses that the
FSF considers compatible with the AGPL (MPL-2.0 and LGPL-2.1-or-later keep their
own file-level or library-level terms and can be combined with AGPL code).

The list is intentionally explicit: upgrading a dependency to a version with a
new license fails the job until a human reviews and adds it here.
"""

import json
import subprocess
import sys
from pathlib import Path

# Identifiers accepted in a dependency's SPDX expression. `AGPL-3.0-or-later`
# is PMP's own license; the rest are permissive or weak copyleft.
ALLOWED_LICENSES = {
    "0BSD",
    "AGPL-3.0-or-later",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "CC0-1.0",
    "CDLA-Permissive-2.0",
    "ISC",
    "LGPL-2.1-or-later",
    "MIT",
    "MPL-2.0",
    "Unicode-3.0",
    "Unicode-DFS-2016",
    "Unlicense",
    "WTFPL",
    "Zlib",
}

# Exceptions allowed after `WITH` (they relax, never restrict, the license).
ALLOWED_EXCEPTIONS = {"LLVM-exception"}

# Historical `MIT/Apache-2.0` means `MIT OR Apache-2.0`.
SEPARATORS = {"/"}
OPERATORS = {"AND", "OR", "WITH", "(", ")"}


def tokenize(expression: str) -> list[str]:
    for separator in SEPARATORS:
        expression = expression.replace(separator, " OR ")
    return expression.replace("(", " ( ").replace(")", " ) ").split()


def main() -> int:
    root = Path(__file__).resolve().parents[2]
    metadata = subprocess.run(
        [
            "cargo",
            "metadata",
            "--format-version",
            "1",
            "--all-features",
            "--locked",
        ],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
    )
    packages = json.loads(metadata.stdout)["packages"]

    problems: list[str] = []
    for package in packages:
        name = f"{package['name']} {package['version']}"
        license_expression = package.get("license")
        if not license_expression:
            problems.append(f"{name}: no SPDX license field")
            continue
        for token in tokenize(license_expression):
            if token in OPERATORS or token in ALLOWED_EXCEPTIONS:
                continue
            if token not in ALLOWED_LICENSES:
                problems.append(
                    f"{name}: '{token}' in '{license_expression}' is not in the allowlist"
                )

    if problems:
        print("Dependency license check failed:", file=sys.stderr)
        for problem in problems:
            print(f"  - {problem}", file=sys.stderr)
        print(
            "Review the license and, if it is AGPL-3.0-compatible, add the "
            "identifier to ALLOWED_LICENSES in this script.",
            file=sys.stderr,
        )
        return 1

    expressions = sorted({package["license"] for package in packages})
    print(f"Dependency license check passed: {len(packages)} packages, "
          f"{len(expressions)} distinct expressions.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
