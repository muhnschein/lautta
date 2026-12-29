# hayro 0.10.0 (patched)

Copy of the crates.io release `hayro 0.10.0` (Apache-2.0 OR MIT, © Laurenz
Stampfl and the hayro contributors, https://github.com/LaurenzV/hayro),
without its example.

One change, in `push_transparency_group` and `pop_transparency_group`: a
transparency group that is not isolated, at full opacity, with blend mode
Normal and no soft mask, is drawn straight onto the page. hayro gives every
group a layer of its own; a Multiply highlight in such a group then has
nothing to blend with and covers the text under it. Drop this copy once a
hayro release does the same.
