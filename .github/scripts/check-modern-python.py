#!/usr/bin/env python3
"""Compile Python source without executing it; extract the literal WinPS 5.1 probes."""

import ast
from pathlib import Path
import sys


def literal_text(expr, known):
    if isinstance(expr, ast.Constant) and isinstance(expr.value, str):
        return expr.value
    if isinstance(expr, ast.BinOp) and isinstance(expr.op, ast.Add):
        return literal_text(expr.left, known) + literal_text(expr.right, known)
    if isinstance(expr, ast.Name) and expr.id in known:
        return known[expr.id]
    if isinstance(expr, ast.Attribute) and isinstance(expr.value, ast.Name):
        key = f"{expr.value.id}.{expr.attr}"
        if key in known:
            return known[key]
    raise ValueError("embedded PowerShell must use static string literals or known literal fragments")


def literal_assignment(tree, name, known):
    stores = [node for node in ast.walk(tree)
              if isinstance(node, ast.Name) and node.id == name and isinstance(node.ctx, ast.Store)]
    assignments = [stmt.value for stmt in tree.body if isinstance(stmt, ast.Assign)
                   and len(stmt.targets) == 1 and isinstance(stmt.targets[0], ast.Name)
                   and stmt.targets[0].id == name]
    if len(stores) != 1 or len(assignments) != 1:
        raise ValueError(f"expected one top-level literal assignment for {name}")
    return literal_text(assignments[0], known)


def main(output, sources):
    # The developer check itself must report an unsupported runtime.
    if sys.version_info < (3, 12):  # noqa: UP036
        raise SystemExit("Script syntax checks require Python 3.12 or newer.")
    trees = {}
    for source in sources:
        path = Path(source)
        tree = ast.parse(path.read_text(encoding="utf-8"), filename=source, feature_version=(3, 12))
        compile(tree, source, "exec")
        trees[path.as_posix()] = tree

    minimized = trees[".github/scripts/smoke-windows-studio-minimized.py"]
    studio = trees[".github/scripts/smoke-windows-studio.py"]
    tray = trees[".github/scripts/smoke-windows-tray-capability.py"]
    fragments = {name: literal_assignment(minimized, name, {}) for name in ("UIA_INIT", "UIA_END")}
    scripts = {
        "uia-preflight.ps1": literal_assignment(minimized, "UIA_PREFLIGHT", fragments),
        "uia-minimized.ps1": literal_assignment(minimized, "READ_UIA", fragments),
        "uia-profile.ps1": literal_assignment(studio, "READ_UIA", {
            f"uia.{name}": fragment for name, fragment in fragments.items()
        }),
        "uia-tray-capability.ps1": literal_assignment(tray, "READ_TRAY_UIA", {
            f"uia.{name}": fragment for name, fragment in fragments.items()
        }),
    }
    for name, script in scripts.items():
        (output / name).write_text(script, encoding="utf-8")
    print(f"Compiled {len(trees)} Python files; extracted {len(scripts)} literal WinPS probes.")


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2:])
