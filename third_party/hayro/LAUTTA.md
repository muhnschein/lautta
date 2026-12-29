# hayro 0.10.0 (patched)

Copy of the crates.io release `hayro 0.10.0` (Apache-2.0 OR MIT, © Laurenz
Stampfl and the hayro contributors, https://github.com/LaurenzV/hayro; sha256
of the `.crate` file:
`6bedb47ffdb2c83fcd15defb207cec51560fdc3bb00a69b971d367bb0756a4c5`), without
its example, changelog and packaging files.

One change, in `push_transparency_group` and `pop_transparency_group`: a
transparency group that is not isolated, at full opacity, with blend mode
Normal and no soft mask, is drawn straight onto the page. hayro gives every
group a layer of its own; a Multiply highlight in such a group then has
nothing to blend with and covers the text under it. hayro-interpret wraps
every image in such a group, so images take this way too. Groups with opacity
or a soft mask keep their layer, and a blend mode inside them still does not
see the page.

Drop this copy, the `[patch.crates-io]` lines in `Cargo.toml` and
`fuzz/Cargo.toml` and the exact version in `crates/lautta-pdf/Cargo.toml` once
a hayro release does the same.
