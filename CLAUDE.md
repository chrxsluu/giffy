# giffy

A Python package with a C encoder that turns a few photos into a wiggle GIF. "Layout" in `README.md` says what each file does.

## Commands

- Run it: `uv run giffy out.gif photo1.jpg photo2.jpg photo3.jpg photo4.jpg`. `--help` lists the modes.
- Tests: `uv run pytest`. One file: `uv run pytest tests/test_modes.py`
- Release: follow "Releasing" in `README.md`. The **release** workflow runs from `main`.

## Good to know

- After changing `src/giffy/_giffy.c`, run `uv sync --reinstall-package giffy`. Without it the tests can use the old build.
- Exact output bytes are only checked on macOS with Pillow 13.0.0; elsewhere those tests are skipped. A change to the bytes should be deliberate.
- Every changelog line starts with its type: `feat:`, `bugfix:`, `perf:`, `deps:`, `docs:`, `chore:` or `security:`.
- This repo is public.
