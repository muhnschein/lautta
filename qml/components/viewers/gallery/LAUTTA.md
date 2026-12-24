# Jolla Gallery's image viewer (adapted)

The image viewer is Jolla Gallery's. These files are adapted
copies, BSD-3-Clause, © Jolla Ltd., Open Mobile Platform LLC and Jolla Mobile
Ltd (the licence and its copyright lines: [`BSD-3-Clause.txt`](BSD-3-Clause.txt);
each file keeps its own SPDX header):

| File | From |
|---|---|
| `FlickableImageView.qml` | [jolla-gallery](https://github.com/sailfishos/jolla-gallery) `f46dfc1` `src/pages/FlickableImageView.qml` |
| `VerticalPageBackHint.qml` | jolla-gallery `f46dfc1` `src/pages/VerticalPageBackHint.qml` |
| `GalleryImage.qml` | [sailfish-components-gallery](https://github.com/sailfishos/sailfish-components-gallery) `2247c60` `src/ImageViewer.qml` |
| `GalleryOverlay.qml` | sailfish-components-gallery `2247c60` `src/GalleryOverlay.qml` |
| `VideoPoster.qml` | sailfish-components-gallery `2247c60` `src/VideoPoster.qml` |

They are copied, not imported: `Sailfish.Gallery`, `com.jolla.gallery` and
`Sailfish.Silica.private` are not Harbour imports. What lautta changed:

- Photos and videos of the folder, in its order (audio keeps its own
  player). The image editor, Ambience and the video's 10 s skips are gone.
- A video shows its poster (system thumbnailer frame, asked with the
  file's type as the Gallery does; none on a server)
  and a play button; nothing plays until tapped. Its player is lautta's
  `../MediaPlayback.qml` (device file, or server stream or download through
  the bridge) in the slot, instead of the Gallery's one player per view: made
  at the first tap on play, gone once the video is no longer current. The
  overlay carries the position slider with elapsed and total time; details
  are for images only. As there, a playing video without its controls holds
  the swipes, and starting it puts the controls away.
- Zooming is lautta's `../ZoomableFlickable.qml` (LGPL-2.1-or-later, the
  behaviour of Silica's private ZoomableFlickable written anew, rules in
  `../ZoomMath.js`), with a double tap besides the pinch. Its drag detector
  is private C++, so a zoomed image holds the swipes and the page's back
  navigation until it is zoomed out.
- Images come through `image://lautta-file/`, upright, decoded in
  parallel at the size they show at (the screen asked as `sourceSize`), and
  stay in Qt's pixmap cache: `../ViewerPrefetch.qml` starts the opened one
  at finger down, swipes back reuse them. The placeholder is the camera's
  EXIF thumbnail, else, for the opened photo only and only once the grid
  showed it, the folder grid's tile (system thumbnailer cache, square crop)
  placed where it sits in the photo, its edges drawn out and blurred over
  the rest of the photo's shape (`../TileFill.qml`): a tile missing from the
  cache is made on Qt's one image thread and holds back the photo. Server images: the
  cached grid thumbnail.
- While a server is out of reach the photo says so in the connection's own
  words (`ServerWait`, `../../ErrorText.js`), over the dimmed placeholder,
  and loads by itself once the server is back.
- SVGs are drawn at the screen's size, and at the zoomed photo's when zoomed
  in, on light grey: black shapes show on the black page.
- Neighbours load only once the current image has, so it gets the cores
  first.
- The overlay's buttons are lautta's actions, signalled to the page
  (`../../../viewers/ImageViewer.qml`): details, Delete, Open with (where the
  Gallery's Edit is), Share, More (the app's own `qml/icons/more.svg`, a
  circle with three dots: the theme has none); the close button is Silica's
  DismissButton's; the fades are `../FadeGradient.qml`.
- Texts are lautta's (`qsTrId("lautta-…")`), the back hint's counter is
  under `/apps/harbour-lautta/hints/`.
