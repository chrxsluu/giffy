# giffy

A Rust library and command, with a Python package on top, that turns a few photos into a wiggle GIF. "Layout" in `README.md` says what each file does.

## Commands

- Run it: `uv run giffy out.gif photo1.jpg photo2.jpg photo3.jpg photo4.jpg`. `--help` lists the modes.
- Tests: `uv run pytest` and `cargo test --release`. One file: `uv run pytest tests/test_modes.py`
- Before a commit: `cargo fmt` and `cargo clippy --all-targets --features python -- -D warnings`
- Release: follow "Releasing" in `README.md`. The **release** workflow runs from `main`.

## Good to know

- `uv run` rebuilds the package when `src/` changes, which takes about a minute.
- The exact bytes of four GIFs are pinned in `tests/test_giffy.py`, for every machine. A change to them should be deliberate.
- The dither + LZW loop exists three times: `portable_row` and `neon_row` in `src/encoder.rs`, and `row` in `src/avx2.rs`. Change all three; a test compares the portable one with the one your machine uses. `cargo clippy --target x86_64-unknown-linux-gnu` checks the AVX2 one from a Mac.
- In `src/avx2.rs`, don't use closures or `array::map` around intrinsics: they compile into function calls and make the loop several times slower.
- Every changelog line starts with its type: `feat:`, `bugfix:`, `perf:`, `deps:`, `docs:`, `chore:` or `security:`.
- This repo is public.
