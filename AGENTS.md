# gst-plugin-splot

GStreamer elements for AV2 on the public Rust API of [Splot](https://github.com/splotlabs/splot).
[README.md](README.md) is the guide for users. This file is for people and agents that change the
code.

## Layout

- `src/<element>/mod.rs` has the public type and the registration. `imp.rs` has the element.
- `src/caps.rs` has the caps that the elements share. Change the table in `README.md` with it.
- `tests/<element>.rs` tests one element with `GstHarness`. `tests/pipeline.rs` tests complete
  pipelines.
- `tests/fixtures/` has synthetic streams from the conformance corpus of Splot.

## Rules

- Splot owns parsing, decoding, encoding and validation. Correct a codec or parser defect in Splot.
  Do not add a workaround here.
- All `splot-*` dependencies use one `rev`, a commit of Splot `main`. Do not commit a path or
  branch dependency.
- Keep each feature independent. A build with only `parser` must not contain codec code.
- No `unsafe` code. Ask the owner before you add it, or before you add a dependency.
- Do not block in a query or in an event that is not serialized. Do not hold a state lock while
  you push a buffer or post a message.
- Support the minimum GStreamer version of the README.
- Each source file starts with the two SPDX lines.
- Use Conventional Commits. A pull request gets one squash commit.

## Checks

Run the commands of "Test" in the README before you push. A new element or property needs a test
and its text in the README.
