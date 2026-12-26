# Changelog

What changed in each release of giffy. The section for a version becomes its GitHub release notes.

Every line starts with its type: `feat:` new behaviour, `bugfix:` something that was broken now works, `perf:` faster or smaller GIFs, `deps:` dependency updates, `docs:` documentation, `chore:` housekeeping, tests and build changes, `security:` security fixes. The release stops if a line in the version's section doesn't.

Versions are MAJOR.MINOR.PATCH:

- **MAJOR:** a change that can break callers, such as a renamed or removed argument or a different default.
- **MINOR:** something new, or a change to the GIFs giffy makes from the same photos and options. Existing calls keep working.
- **PATCH:** a fix, a speed-up or a docs change that leaves the GIFs byte-for-byte the same.

While the version starts with 0, a MINOR bump may also break callers. The notes say so when it does.

## [Unreleased]

- docs: the README links to inagiffy.app, where you can try giffy in the browser.

## [0.3.0] - 2026-12-25

- feat: giffy runs as WebAssembly, so a web page can make GIFs on the visitor's own device. Without threads there, it runs on the calling thread. The GIFs are byte-for-byte the same.
- feat: Rust callers can pass a photo as the bytes of its file, with `Source::Bytes`. Code that matches on every kind of `Source` needs a new arm.
- feat: `giffy::VERSION` says which version a Rust program was built with.
- chore: every pull request builds giffy for the browser, and runs it as WebAssembly to compare its GIFs with the native ones.

## [0.2.0] - 2026-12-25

- feat: giffy is now written in Rust. Existing calls keep working. The GIFs' bytes change, but they look the same.
- perf: 2 to 3.4 times as fast on all cores of an M2 Pro: a full-size GIF from four 5 MP photos takes 40 ms instead of 139, and a 1080 px one 27 ms instead of 70. On a 4-core Intel N150 it is about 1.3 times as fast. Files are about the same size. Very dark photos gain less, and at full size on a single thread they are up to 12% slower.
- perf: installing needs no compiler on Linux (x86-64 and ARM) and Apple silicon: every release has ready-made packages.
- feat: a standalone `giffy` program, attached to every release, for use without Python.
- feat: the same photos give the same bytes on every machine, not only for every thread count.
- feat: `threads` now defaults to one per core instead of at most 4, and `width` can't enlarge a GIF past 50 MP.
- deps: Pillow is only needed for photos passed as Pillow images, and for files other than JPEG and PNG. The `giffy` command takes JPEG and PNG files.
- bugfix: photos given as files and as Pillow images can be mixed in one shot, also with a `width`.
- chore: JPEG, PNG, resizing and encoding all run in Rust; the C encoder is gone. Installing from source now needs Rust instead of a C compiler and Python headers.

## [0.1.2] - 2026-12-21

- docs: `encode_shot` now says exactly what `lossy` limits: how much further from its dithered target colour a pixel may go to make the file smaller.
- chore: the internals are tidied, with clearer names, smaller functions and no duplicate tests. The GIFs are byte-for-byte the same.
- chore: every pull request is tested on Linux and macOS, with the oldest and the newest supported Pillow.
- chore: releases start from a **Run workflow** button on GitHub, which creates the version tag and the release. `tools/release.sh` is gone.

## [0.1.1] - 2026-11-15

- docs: the repo is public, so installing needs no GitHub login.
- chore: every release is a `vX.Y.Z` tag, so a project that pins giffy moves to a new release by changing the tag.

## [0.1.0] - 2026-11-04

- feat: the first version, as used by shimmy: a shared Wu palette, Floyd–Steinberg dither with lossy LZW, repeated frames encoded once, and the same bytes for any thread count.
- feat: three modes: `normal`, `loop` and `shimmy` (the default: loop, lined up on the centre, lighting evened between lenses).
- feat: `encode_shot` returns the alignment, so the full-size GIF can reuse the preview's.
- security: photos over 50 MP are rejected from their header, before decoding.

[Unreleased]: https://github.com/chrxsluu/giffy/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/chrxsluu/giffy/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/chrxsluu/giffy/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/chrxsluu/giffy/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/chrxsluu/giffy/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/chrxsluu/giffy/releases/tag/v0.1.0
