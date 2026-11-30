"""Applies DSA's patches to the translator for one Android version, in a tree fetch-source.py
made or in a full Digitalis checkout.

    uv run dsa/guest/arm-translation/apply-patches.py --android android17 --top <tree>
    uv run dsa/guest/arm-translation/apply-patches.py --android android17 --top <tree> --check

Each patches/<project>/<android>/NNNN-*.patch applies with `git apply` in <tree>/<project>, in
order, the same way the framework build applies its own (dsa/guest/framework/apply-patches.py,
whose code this runs). A patch that does not apply exactly stops it: a patch applied in part,
or with fuzz to other source than it was made for, is not the change that was reviewed. With
--check nothing is changed. <tree>/.dsa-translator-patches.json then lists what was applied.
"""

import argparse
import importlib.util
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import digitalis_lock  # noqa: E402

_SPEC = importlib.util.spec_from_file_location(
    "framework_apply_patches", HERE.parent / "framework" / "apply-patches.py")
framework_apply = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(framework_apply)
PatchError = framework_apply.PatchError


def apply_patches(android, top, check=False, patches=digitalis_lock.PATCHES):
    """Applies (or with `check` only tries) every translator patch for `android` under `top`,
    and returns what it applied as (project, patch name, SHA-256). A version without patches
    applies nothing."""
    digitalis_lock.version_entry(digitalis_lock.load(patches=patches), android)
    if not digitalis_lock.patch_files(android, patches):
        return []
    return framework_apply.apply_patches(android, top, check, patches=patches)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--android", required=True)
    parser.add_argument("--top", type=Path, required=True)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    try:
        done = apply_patches(args.android, args.top, args.check)
    except (PatchError, digitalis_lock.LockError) as e:
        raise SystemExit(str(e))
    if not args.check:
        (args.top / ".dsa-translator-patches.json").write_text(json.dumps(
            [{"project": p, "patch": n, "sha256": s} for p, n, s in done], indent=2) + "\n")
    print(f"{len(done)} translator patches {'apply' if args.check else 'applied'} for {args.android}")


if __name__ == "__main__":
    sys.exit(main())
