// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{parse_uri, qstr, run_then};
use crate::runtime::{core, handle};
use cpp::cpp;
use lautta_core::app_viewers::{
    parse_image_uri, parse_thumb_id, viewer_decode_size, GalleryItem, PreviewKind,
};
use lautta_core::error::ErrorKind;
use lautta_core::num::Num;
use lautta_core::preview::svg::svg_refusal;
use qmetaobject::prelude::*;
use qmetaobject::qml_register_type;
use std::collections::HashMap;
use std::os::raw::c_void;
use std::sync::Mutex;

pub fn register() {
    qml_register_type::<GalleryListModel>(&crate::qml_uri(), 1, 0, &crate::cstr("GalleryListModel"));
}

const ROLE_URI: i32 = 0x100;
const ROLE_NAME: i32 = 0x101;
const ROLE_SIZE: i32 = 0x102;
const ROLE_VIDEO: i32 = 0x103;
const ROLE_MIME: i32 = 0x104;

#[derive(QObject, Default)]
pub struct GalleryListModel {
    base: qt_base_class!(trait QAbstractListModel),
    folderUri: qt_property!(QString; WRITE setFolderUri NOTIFY folderUriChanged),
    folderUriChanged: qt_signal!(),
    loading: qt_property!(bool; NOTIFY stateChanged),
    count: qt_property!(i32; NOTIFY stateChanged),
    errorKind: qt_property!(QString; NOTIFY stateChanged),
    errorMessage: qt_property!(QString; NOTIFY stateChanged),
    stateChanged: qt_signal!(),
    held: qt_property!(bool; WRITE setHeld),
    indexOf: qt_method!(fn(&self, uri: QString) -> i32),
    reload: qt_method!(fn(&mut self)),
    items: Vec<GalleryItem>,
    listed: Option<Vec<GalleryItem>>,
    generation: u64,
}

lautta_core::opaque_debug!(GalleryListModel);

impl Drop for GalleryListModel {
    fn drop(&mut self) {
        if let Some(core) = core() {
            core.forget_shown_images();
        }
    }
}

#[allow(clippy::needless_pass_by_value)]
impl GalleryListModel {
    fn setFolderUri(&mut self, value: QString) {
        if self.folderUri == value {
            return;
        }
        self.folderUri = value;
        self.folderUriChanged();
        self.reload();
    }

    fn reload(&mut self) {
        self.generation = self.generation.saturating_add(1);
        let gen = self.generation;
        let (Some(core), Some(folder)) = (core(), parse_uri(&self.folderUri)) else {
            return;
        };
        self.loading = true;
        self.errorKind = QString::default();
        self.stateChanged();
        run_then(
            self,
            async move { core.list_gallery(&folder).await },
            move |me, res| {
                if me.generation != gen {
                    return;
                }
                match res {
                    Ok(items) => {
                        me.listed = Some(items);
                        me.show_listed();
                    }
                    Err(e) => {
                        me.loading = false;
                        me.errorKind = qstr(e.kind.name());
                        me.errorMessage = qstr(&e.message);
                        me.stateChanged();
                    }
                }
            },
        );
    }

    fn setHeld(&mut self, held: bool) {
        self.held = held;
        if self.listed.is_some() {
            run_then(self, async { Ok(()) }, |me, _| me.show_listed());
        }
    }

    fn show_listed(&mut self) {
        if self.held {
            return;
        }
        if let Some(items) = self.listed.take() {
            self.loading = false;
            self.replace(items);
            self.stateChanged();
        }
    }

    fn replace(&mut self, items: Vec<GalleryItem>) {
        self.begin_reset_model();
        self.count = i32::try_from(items.len()).unwrap_or(i32::MAX);
        self.items = items;
        self.end_reset_model();
    }

    fn indexOf(&self, uri: QString) -> i32 {
        let Some(u) = parse_uri(&uri) else {
            return -1;
        };
        self.items
            .iter()
            .position(|i| i.uri == u)
            .and_then(|p| i32::try_from(p).ok())
            .unwrap_or(-1)
    }
}

impl QAbstractListModel for GalleryListModel {
    fn row_count(&self) -> i32 {
        self.count
    }

    fn data(&self, index: QModelIndex, role: i32) -> QVariant {
        let Some(item) = usize::try_from(index.row()).ok().and_then(|r| self.items.get(r)) else {
            return QVariant::default();
        };
        match role {
            ROLE_URI => qstr(&item.uri.to_string()).into(),
            ROLE_NAME => qstr(&item.name).into(),
            ROLE_SIZE => item.size.map_or(-1.0, Num::to_f64).into(),
            ROLE_VIDEO => item.video.into(),
            ROLE_MIME => qstr(&item.mime).into(),
            _ => QVariant::default(),
        }
    }

    fn role_names(&self) -> HashMap<i32, QByteArray> {
        let mut m = HashMap::new();
        m.insert(ROLE_URI, "uri".into());
        m.insert(ROLE_NAME, "name".into());
        m.insert(ROLE_SIZE, "size".into());
        m.insert(ROLE_VIDEO, "video".into());
        m.insert(ROLE_MIME, "mimeType".into());
        m
    }
}

cpp! {{
    #include <QtGui/QImage>
    #include <QtGui/QPainter>

    static qreal lauttaRatio(const QSize &shown, int w, int h)
    {
        const qreal rw = w > 0 ? qreal(w) / shown.width() : 1e9;
        const qreal rh = h > 0 ? qreal(h) / shown.height() : 1e9;
        return qMin(rw, rh);
    }

    static QSize lauttaDrawnSize(const QSize &shown, int w, int h)
    {
        return shown * qMax(lauttaRatio(shown, w, h), lauttaRatio(shown, h, w));
    }

    static qreal lauttaCoverRatio(const QSize &shown, int w, int h)
    {
        return qMax(qreal(w) / shown.width(), qreal(h) / shown.height());
    }

    static void lauttaLightBehind(QImage *image)
    {
        QPainter painter(image);
        painter.setCompositionMode(QPainter::CompositionMode_DestinationOver);
        painter.fillRect(image->rect(), QColor(0xd8, 0xd8, 0xd8));
    }
}}

cpp! {{
    #include <QtQuick/QQuickImageProvider>
    #include <QtQuick/QQuickTextureFactory>
    #include <QtQml/QQmlEngine>
    #include <QtGui/QImage>
    #include <QtGui/QImageReader>
    #include <QtCore/QBuffer>
    #include <QtCore/QMutex>
    #include <QtCore/QMutexLocker>
    #include <QtCore/QMetaObject>
    #include <memory>

    struct LauttaImageState {
        QMutex mutex;
        QImage image;
        QString error;
        bool canceled = false;
        QObject *response = nullptr;
        quint64 id = 0;
    };

    static void lauttaImageCancelRequest(quint64 id);

    class LauttaImageResponse : public QQuickImageResponse {
    public:
        explicit LauttaImageResponse(std::shared_ptr<LauttaImageState> s) : state(std::move(s)) {}
        ~LauttaImageResponse() override { detach(); }

        QQuickTextureFactory *textureFactory() const override
        {
            return QQuickTextureFactory::textureFactoryForImage(state->image);
        }
        QString errorString() const override { return state->error; }
        void cancel() override
        {
            detach();
            lauttaImageCancelRequest(state->id);
            QMetaObject::invokeMethod(this, "finished", Qt::QueuedConnection);
        }

        std::shared_ptr<LauttaImageState> state;

    private:
        void detach()
        {
            QMutexLocker lock(&state->mutex);
            state->canceled = true;
            state->response = nullptr;
        }
    };

    static void lauttaImageDone(void *handle, const char *data, size_t len, int w, int h,
                                int orientation, bool viewer, const QSize &exact, const char *err,
                                size_t errLen)
    {
        std::unique_ptr<std::shared_ptr<LauttaImageState>> owner(
            static_cast<std::shared_ptr<LauttaImageState> *>(handle));
        LauttaImageState *s = owner->get();
        QImage image;
        QString error;
        if (err) {
            error = QString::fromUtf8(err, static_cast<int>(errLen));
        } else {
            QByteArray bytes = QByteArray::fromRawData(data, static_cast<int>(len));
            QBuffer buffer(&bytes);
            buffer.open(QIODevice::ReadOnly);
            QImageReader reader(&buffer);
            reader.setAutoTransform(viewer);
            const bool svg = reader.format().startsWith("svg");
            QSize size = reader.size();
            if (svg && !size.isEmpty() && w > 0 && h > 0) {
                reader.setScaledSize(lauttaDrawnSize(size, w, h).expandedTo(QSize(1, 1)));
            } else if (exact.isValid()) {
                if (!exact.isEmpty())
                    reader.setScaledSize(exact);
            } else if (size.isValid() && (w > 0 || h > 0)) {
                const qreal ratio = lauttaCoverRatio(viewer && orientation >= 5 ? size.transposed() : size, w, h);
                if (ratio < 1.0) {
                    QSize target(qMax(1, qRound(size.width() * ratio)), qMax(1, qRound(size.height() * ratio)));
                    reader.setScaledSize(target);
                }
            }
            image = reader.read();
            if (svg && viewer && !image.isNull())
                lauttaLightBehind(&image);
            if (image.isNull())
                error = reader.errorString().isEmpty() ? QStringLiteral("not an image") : reader.errorString();
        }
        QMutexLocker lock(&s->mutex);
        s->image = image;
        s->error = error;
        if (!s->canceled && s->response)
            QMetaObject::invokeMethod(s->response, "finished", Qt::QueuedConnection);
    }

    static void lauttaImageDoneRgba(void *handle, const uchar *data, int w, int h)
    {
        std::unique_ptr<std::shared_ptr<LauttaImageState>> owner(
            static_cast<std::shared_ptr<LauttaImageState> *>(handle));
        LauttaImageState *s = owner->get();
        QImage image = QImage(data, w, h, w * 4, QImage::Format_RGBA8888_Premultiplied).copy();
        QMutexLocker lock(&s->mutex);
        s->image = image;
        if (!s->canceled && s->response)
            QMetaObject::invokeMethod(s->response, "finished", Qt::QueuedConnection);
    }

    class LauttaImageProvider : public QQuickAsyncImageProvider {
    public:
        explicit LauttaImageProvider(int kind) : m_kind(kind) {}

        QQuickImageResponse *requestImageResponse(const QString &id, const QSize &requestedSize) override
        {
            static quint64 counter = 0;
            auto state = std::make_shared<LauttaImageState>();
            state->id = ++counter;
            auto *response = new LauttaImageResponse(state);
            state->response = response;
            auto *handle = new std::shared_ptr<LauttaImageState>(state);
            const QByteArray utf8 = id.toUtf8();
            const char *idData = utf8.constData();
            const size_t idLen = static_cast<size_t>(utf8.size());
            const int kind = m_kind;
            const int w = requestedSize.width();
            const int h = requestedSize.height();
            const quint64 reqId = state->id;
            rust!(Lautta_image_request [kind: i32 as "int", idData: *const u8 as "const char*",
                                        idLen: usize as "size_t", w: i32 as "int", h: i32 as "int",
                                        reqId: u64 as "quint64", handle: *mut c_void as "void*"] {
                request(kind, idData, idLen, w, h, reqId, handle);
            });
            return response;
        }

    private:
        int m_kind;
    };

    static void lauttaImageCancelRequest(quint64 id)
    {
        rust!(Lautta_image_cancel [id: u64 as "quint64"] { cancel(id); });
    }

    static void lauttaRegisterImageProviders(QQmlEngine *engine)
    {
        engine->addImageProvider(QStringLiteral("lautta-thumb"), new LauttaImageProvider(0));
        engine->addImageProvider(QStringLiteral("lautta-file"), new LauttaImageProvider(1));
        engine->addImageProvider(QStringLiteral("lautta-pdf"), new LauttaImageProvider(2));
        engine->addImageProvider(QStringLiteral("lautta-cover"), new LauttaImageProvider(3));
        engine->addImageProvider(QStringLiteral("lautta-pdf-thumb"), new LauttaImageProvider(4));
        engine->addImageProvider(QStringLiteral("lautta-icon"), new LauttaIconProvider());
    }
}}

const KIND_THUMB: i32 = 0;
const KIND_PDF: i32 = 2;
const KIND_COVER: i32 = 3;
const KIND_PDF_THUMB: i32 = 4;

pub(crate) type Canceller = Box<dyn FnOnce() + Send>;

static CANCELLERS: Mutex<Option<HashMap<u64, Canceller>>> = Mutex::new(None);

fn cancellers() -> std::sync::MutexGuard<'static, Option<HashMap<u64, Canceller>>> {
    CANCELLERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

enum View {
    Tile,
    Viewer(Option<(i32, i32)>),
}

const NO_SIZE: (i32, i32) = (i32::MIN, i32::MIN);

pub(crate) struct Reply(*mut c_void);

// SAFETY: the handle is a reply object that the C++ side accepts from any thread, once.
unsafe impl Send for Reply {}

impl Reply {
    #[allow(clippy::needless_pass_by_value)]
    fn done(self, bytes: &[u8], (w, h): (i32, i32), orientation: u8, view: View) {
        if let Some(why) = svg_refusal(bytes) {
            return self.fail(&format!("{}: {}", ErrorKind::Unsupported.name(), why.message()));
        }
        let handle = self.take();
        let (data, len) = (bytes.as_ptr(), bytes.len());
        let orientation = i32::from(orientation);
        let (viewer, (ew, eh)) = match view {
            View::Tile => (false, NO_SIZE),
            View::Viewer(exact) => (true, exact.unwrap_or(NO_SIZE)),
        };
        // SAFETY: `handle` is unused so far, and `bytes` outlives the call, which copies it.
        unsafe {
            cpp!([handle as "void*", data as "const char*", len as "size_t", w as "int", h as "int",
                  orientation as "int", viewer as "bool", ew as "int", eh as "int"] {
                lauttaImageDone(handle, data, len, w, h, orientation, viewer, QSize(ew, eh), nullptr, 0);
            });
        }
    }

    pub(crate) fn done_rgba(self, rgba: &[u8], w: u32, h: u32) {
        let (Ok(w), Ok(h)) = (i32::try_from(w), i32::try_from(h)) else {
            return self.fail("page too large");
        };
        if rgba.len() != w.to_usize().saturating_mul(h.to_usize()).saturating_mul(4) {
            return self.fail("bad page buffer");
        }
        let handle = self.take();
        let data = rgba.as_ptr();
        // SAFETY: `handle` is unused so far, and `rgba` holds `w * h * 4` bytes and outlives the call, which copies it.
        unsafe {
            cpp!([handle as "void*", data as "const uchar*", w as "int", h as "int"] {
                lauttaImageDoneRgba(handle, data, w, h);
            });
        }
    }

    pub(crate) fn fail(self, message: &str) {
        let handle = self.take();
        let (data, len) = (message.as_ptr(), message.len());
        // SAFETY: `handle` is unused so far, and `message` outlives the call, which copies it.
        unsafe {
            cpp!([handle as "void*", data as "const char*", len as "size_t"] {
                lauttaImageDone(handle, nullptr, 0, 0, 0, 1, false, QSize(), data, len);
            });
        }
    }

    #[allow(clippy::mem_forget)]
    fn take(self) -> *mut c_void {
        let p = self.0;
        std::mem::forget(self);
        p
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        Self(self.0).fail("canceled");
    }
}

pub(crate) fn spawn_cancellable(id: u64, work: impl std::future::Future<Output = ()> + Send + 'static) {
    let mut list = cancellers();
    let task = handle().spawn(work);
    list.get_or_insert_with(HashMap::new)
        .insert(id, Box::new(move || task.abort()));
}

pub(crate) fn finished(id: u64) {
    cancellers().get_or_insert_with(HashMap::new).remove(&id);
}

fn finish_error(reply: Reply, id: u64, e: &lautta_core::Error) {
    cancellers().get_or_insert_with(HashMap::new).remove(&id);
    reply.fail(&format!("{}: {}", e.kind.name(), e.message));
}

fn request(kind: i32, id_data: *const u8, id_len: usize, w: i32, h: i32, req: u64, handle: *mut c_void) {
    let reply = Reply(handle);
    // SAFETY: the C++ caller passes the data and size of a `QByteArray` that outlives this call.
    let id = unsafe { std::slice::from_raw_parts(id_data, id_len) };
    let id = String::from_utf8_lossy(id).into_owned();
    let Some(core) = core() else {
        reply.fail("the app is not ready");
        return;
    };
    if kind == KIND_THUMB || kind == KIND_COVER {
        thumb_request(core, &id, kind, (w, h), req, reply);
    } else if kind == KIND_PDF {
        super::pdf::page_request(core, &id, w, req, reply);
    } else if kind == KIND_PDF_THUMB {
        super::pdf::thumb_request(core, &id, w, req, reply);
    } else {
        file_request(core, &id, (w, h), req, reply);
    }
}

fn thumb_request(
    core: std::sync::Arc<lautta_core::app::Core>,
    id: &str,
    kind: i32,
    shown: (i32, i32),
    req: u64,
    reply: Reply,
) {
    let (id, preview) = preview_kind(id, kind);
    let Some(thumb) = parse_thumb_id(id) else {
        reply.fail("bad thumbnail id");
        return;
    };
    if thumb.embedded {
        spawn_cancellable(req, async move {
            let res = core.viewer_preview(&thumb.uri, thumb.size).await;
            finished(req);
            answer(reply, res.as_deref(), shown);
        });
        return;
    }
    let previews = match core.previews(&handle()) {
        Ok(p) => p,
        Err(e) => return finish_error(reply, req, &e),
    };
    spawn_cancellable(req, async move {
        let res = previews.show(&core, &thumb, preview).await;
        finished(req);
        answer(reply, res.as_deref().map(Vec::as_slice), shown);
    });
}

fn answer(reply: Reply, made: Result<&[u8], &lautta_core::Error>, shown: (i32, i32)) {
    match made {
        Ok(bytes) => reply.done(bytes, shown, 1, View::Tile),
        Err(e) => reply.fail(&format!("{}: {}", e.kind.name(), e.message)),
    }
}

fn preview_kind(id: &str, kind: i32) -> (&str, PreviewKind) {
    if kind != KIND_COVER {
        return (id, PreviewKind::Thumb);
    }
    match id.strip_suffix("&glow=1") {
        Some(rest) => (rest, PreviewKind::Glow),
        None => (id, PreviewKind::Cover),
    }
}

fn file_request(
    core: std::sync::Arc<lautta_core::app::Core>,
    id: &str,
    size: (i32, i32),
    req: u64,
    reply: Reply,
) {
    let Some(uri) = parse_image_uri(id) else {
        reply.fail("bad image id");
        return;
    };
    spawn_cancellable(req, async move {
        let res = core.shown_image(&uri).await;
        cancellers().get_or_insert_with(HashMap::new).remove(&req);
        match res {
            Ok(img) => {
                tokio::task::spawn_blocking(move || {
                    let view = View::Viewer(screen_decode_size(&img.bytes, size));
                    reply.done(&img.bytes, size, img.orientation, view);
                })
                .await
                .ok();
            }
            Err(e) => reply.fail(&format!("{}: {}", e.kind.name(), e.message)),
        }
    });
}

fn screen_decode_size(bytes: &[u8], (w, h): (i32, i32)) -> Option<(i32, i32)> {
    let screen = (u32::try_from(w).ok()?, u32::try_from(h).ok()?);
    if screen.0 == 0 || screen.1 == 0 {
        return None;
    }
    let side = |v: u32| i32::try_from(v).unwrap_or(0);
    Some(viewer_decode_size(bytes, screen).map_or((0, 0), |(dw, dh)| (side(dw), side(dh))))
}

fn cancel(id: u64) {
    let canceller = cancellers().get_or_insert_with(HashMap::new).remove(&id);
    if let Some(c) = canceller {
        c();
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use lautta_core::error::{Error, ErrorKind};
    use lautta_core::locations::{Location, LocationKind};
    use lautta_core::provider::memory::MemoryProvider;
    use std::fmt::Write as _;
    use std::sync::Arc;

    cpp! {{
        #include <QtGui/QGuiApplication>
        #include <QtCore/QEventLoop>
        #include <QtCore/QTimer>

        static void lauttaTestApp()
        {
            static int argc = 1;
            static char arg0[] = "test";
            static char *argv[] = {arg0, nullptr};
            static QGuiApplication *app = new QGuiApplication(argc, argv);
            Q_UNUSED(app);
        }

        static QString lauttaProbe(const char *provider, const QString &id, int rw, int rh, int *w, int *h,
                                  quint32 *corner)
        {
            lauttaTestApp();
            QQmlEngine engine;
            lauttaRegisterImageProviders(&engine);
            auto *p = static_cast<LauttaImageProvider *>(engine.imageProvider(QString::fromLatin1(provider)));
            QQuickImageResponse *r = p->requestImageResponse(id, QSize(rw, rh));
            QEventLoop loop;
            QObject::connect(r, &QQuickImageResponse::finished, &loop, &QEventLoop::quit);
            QTimer::singleShot(15000, &loop, &QEventLoop::quit);
            loop.exec();
            QString error = r->errorString();
            QQuickTextureFactory *f = r->textureFactory();
            QSize size = f ? f->textureSize() : QSize();
            *corner = size.isEmpty() ? 0 : f->image().pixel(0, 0);
            delete f;
            delete r;
            *w = size.width();
            *h = size.height();
            return error.isEmpty() && size.isEmpty() ? QStringLiteral("timeout") : error;
        }

        static bool lauttaCanceledFinishes(const char *provider, const QString &id)
        {
            lauttaTestApp();
            QQmlEngine engine;
            lauttaRegisterImageProviders(&engine);
            auto *p = static_cast<LauttaImageProvider *>(engine.imageProvider(QString::fromLatin1(provider)));
            QQuickImageResponse *r = p->requestImageResponse(id, QSize(0, 0));
            bool finished = false;
            QEventLoop loop;
            QObject::connect(r, &QQuickImageResponse::finished, &loop, [&] { finished = true; loop.quit(); });
            r->cancel();
            QTimer::singleShot(15000, &loop, &QEventLoop::quit);
            loop.exec();
            delete r;
            return finished;
        }

        static QByteArray lauttaTestImage(int w, int h, const char *format)
        {
            QImage img(w, h, QImage::Format_RGB32);
            img.fill(Qt::red);
            QByteArray out;
            QBuffer buffer(&out);
            buffer.open(QIODevice::WriteOnly);
            img.save(&buffer, format);
            return out;
        }
    }}

    fn probe(provider: &str, id: &str, req: (i32, i32)) -> (String, i32, i32) {
        let (error, w, h, _) = probe_corner(provider, id, req);
        (error, w, h)
    }

    fn probe_corner(provider: &str, id: &str, req: (i32, i32)) -> (String, i32, i32, u32) {
        let provider = std::ffi::CString::new(provider).unwrap();
        let id = QString::from(id);
        let (mut w, mut h) = (0i32, 0i32);
        let mut corner = 0u32;
        let (pw, ph, pc) = (&raw mut w, &raw mut h, &raw mut corner);
        let p = provider.as_ptr();
        let (rw, rh) = req;
        // SAFETY: `p` ends with a null byte, and every pointer outlives the call.
        let err = unsafe {
            cpp!([p as "const char*", id as "QString", rw as "int", rh as "int", pw as "int*", ph as "int*",
                  pc as "quint32*"]
                 -> QString as "QString" {
                return lauttaProbe(p, id, rw, rh, pw, ph, pc);
            })
        };
        (err.to_string(), w, h, corner)
    }

    fn test_core() -> Arc<lautta_core::app::Core> {
        static CORE: std::sync::OnceLock<(tempfile::TempDir, Arc<lautta_core::app::Core>)> =
            std::sync::OnceLock::new();
        let (_, core) = CORE.get_or_init(|| {
            std::env::set_var("QT_QPA_PLATFORM", "offscreen");
            let home = tempfile::tempdir().unwrap();
            let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
            (home, core)
        });
        Arc::clone(core)
    }

    fn canceled_finishes(provider: &str, id: &str) -> bool {
        let provider = std::ffi::CString::new(provider).unwrap();
        let p = provider.as_ptr();
        let id = QString::from(id);
        // SAFETY: `p` ends with a null byte and outlives the call.
        unsafe {
            cpp!([p as "const char*", id as "QString"] -> bool as "bool" {
                return lauttaCanceledFinishes(p, id);
            })
        }
    }

    fn test_image(w: i32, h: i32, format: &str) -> Vec<u8> {
        let format = std::ffi::CString::new(format).unwrap();
        let f = format.as_ptr();
        let bytes = cpp!(unsafe [w as "int", h as "int", f as "const char*"] -> QByteArray as "QByteArray" {
            return lauttaTestImage(w, h, f);
        });
        bytes.to_slice().to_vec()
    }

    fn nested_svg(depth: usize) -> Vec<u8> {
        let mut svg = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200">"#);
        svg.push_str(&"<g>".repeat(depth - 1));
        svg.push_str(r#"<rect width="400" height="200" fill="red"/>"#);
        svg.push_str(&"</g>".repeat(depth - 1));
        svg.push_str("</svg>");
        svg.into_bytes()
    }

    fn svg(w: u32, h: u32, drawn: &str) -> Vec<u8> {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">{drawn}</svg>"#
        )
        .into_bytes()
    }

    fn clear_png() -> Vec<u8> {
        let bytes = cpp!(unsafe [] -> QByteArray as "QByteArray" {
            QImage image(24, 24, QImage::Format_ARGB32);
            image.fill(Qt::transparent);
            QByteArray out;
            QBuffer buffer(&out);
            buffer.open(QIODevice::WriteOnly);
            image.save(&buffer, "PNG");
            return out;
        });
        bytes.to_slice().to_vec()
    }

    fn served(id: &str) -> MemoryProvider {
        let nas = MemoryProvider::default();
        let kind = LocationKind::Server {
            provider: "sftp".into(),
        };
        let loc = Location::remote(id, kind, "NAS", None);
        test_core().locations.register(loc, Arc::new(nas.clone()));
        nas
    }

    fn test_jpeg(w: i32, h: i32) -> Vec<u8> {
        test_image(w, h, "JPEG")
    }

    fn with_orientation(jpeg: &[u8], orientation: u16) -> Vec<u8> {
        with_exif(jpeg, orientation, None)
    }

    fn with_exif(jpeg: &[u8], orientation: u16, thumb: Option<&[u8]>) -> Vec<u8> {
        let mut tiff = vec![b'I', b'I', 0x2a, 0, 8, 0, 0, 0, 1, 0];
        tiff.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0]);
        tiff.extend_from_slice(&orientation.to_le_bytes());
        tiff.extend_from_slice(&[0, 0]);
        match thumb {
            None => tiff.extend_from_slice(&[0, 0, 0, 0]),
            Some(t) => {
                tiff.extend_from_slice(&26u32.to_le_bytes());
                tiff.extend_from_slice(&[2, 0, 0x01, 0x02, 4, 0, 1, 0, 0, 0]);
                tiff.extend_from_slice(&56u32.to_le_bytes());
                tiff.extend_from_slice(&[0x02, 0x02, 4, 0, 1, 0, 0, 0]);
                tiff.extend_from_slice(&u32::try_from(t.len()).unwrap().to_le_bytes());
                tiff.extend_from_slice(&[0, 0, 0, 0]);
                tiff.extend_from_slice(t);
            }
        }
        let mut out = vec![0xff, 0xd8, 0xff, 0xe1];
        out.extend_from_slice(&u16::try_from(2 + 6 + tiff.len()).unwrap().to_be_bytes());
        out.extend_from_slice(b"Exif\0\0");
        out.extend_from_slice(&tiff);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    #[test]
    fn a_request_that_ends_at_once_leaves_no_canceller() {
        own_process!();
        let _core = test_core();
        let first = 1u64 << 62;
        let ids = first..first + 2000;
        let (done, ended) = std::sync::mpsc::channel();
        for id in ids.clone() {
            let done = done.clone();
            spawn_cancellable(id, async move {
                finished(id);
                done.send(id).ok();
            });
        }
        for _ in ids.clone() {
            ended
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("every request ends");
        }
        let left = cancellers()
            .as_ref()
            .map_or(0, |list| list.keys().filter(|id| ids.contains(id)).count());
        assert_eq!(left, 0);
    }

    #[test]
    fn a_canceled_image_request_still_finishes_so_qt_can_delete_it() {
        own_process!();
        let core = test_core();
        let nas = MemoryProvider::default();
        nas.add_file("p/photo.jpg", &test_jpeg(800, 600), 1);
        let loc = Location::remote(
            "nv-qt-cancel",
            LocationKind::Server {
                provider: "sftp".into(),
            },
            "NAS",
            None,
        );
        core.locations.register(loc, Arc::new(nas));
        for provider in ["lautta-file", "lautta-thumb"] {
            assert!(
                canceled_finishes(provider, "lautta://nv-qt-cancel/p/photo.jpg?size=64"),
                "{provider}: no finished() after cancel, Qt never deletes the response"
            );
        }
    }

    #[test]
    fn a_tile_and_a_photo_load_by_themselves_once_their_server_is_back() {
        own_process!();
        let (core, nas) = (test_core(), served("nv-qt-back"));
        nas.add_file("p/a.jpg", &test_jpeg(200, 100), 1);
        let uri = "lautta://nv-qt-back/p/a.jpg";
        for (provider, call, id) in [
            ("lautta-thumb", "stat", format!("{uri}?size=128")),
            ("lautta-file", "open_read", uri.to_owned()),
        ] {
            nas.fail_next(call, "p/a.jpg", Error::kind(ErrorKind::ConnectionLost));
            let back = Arc::clone(&core);
            nas.call_on_next(call, "p/a.jpg", move || back.server_returned("nv-qt-back"));
            let (e, w, _) = probe(provider, &id, (0, 0));
            assert_eq!((e.as_str(), w > 0), ("", true), "{provider}");
        }
    }

    #[test]
    fn an_svg_is_drawn_at_the_size_it_shows_at() {
        own_process!();
        let nas = served("nv-qt-svg");
        nas.add_file("icon.svg", &svg(24, 24, ""), 1);
        nas.add_file("wide.svg", &svg(40, 10, ""), 1);
        nas.add_file("huge.svg", &svg(40_000, 20_000, ""), 1);
        nas.add_file("line.svg", &svg(10_000, 1, ""), 1);
        for (kind, name, request, drawn) in [
            ("lautta-file", "icon.svg", (108, 228), (108, 108)),
            ("lautta-file", "icon.svg", (326, 326), (326, 326)),
            ("lautta-file", "wide.svg", (108, 228), (228, 57)),
            ("lautta-file", "huge.svg", (108, 228), (216, 108)),
            ("lautta-file", "line.svg", (108, 228), (228, 1)),
            ("lautta-file", "icon.svg", (0, 0), (24, 24)),
            ("lautta-file", "icon.svg", (108, 0), (24, 24)),
            ("lautta-thumb", "icon.svg", (64, 64), (64, 64)),
            ("lautta-thumb", "wide.svg", (64, 64), (64, 16)),
        ] {
            let query = if kind == "lautta-thumb" { "?size=64" } else { "" };
            let (e, w, h) = probe(kind, &format!("lautta://nv-qt-svg/{name}{query}"), request);
            assert_eq!((e.as_str(), (w, h)), ("", drawn), "{kind} {name} {request:?}");
        }
    }

    #[test]
    fn only_the_clear_parts_of_an_svg_in_the_viewer_turn_light() {
        const LIGHT: u32 = 0xffd8_d8d8;

        const CLEAR: u32 = 0;

        own_process!();
        let nas = served("nv-qt-clear");
        nas.add_file("clear.svg", &svg(24, 24, r#"<circle cx="12" cy="12" r="6"/>"#), 1);
        nas.add_file(
            "full.svg",
            &svg(24, 24, r##"<rect width="24" height="24" fill="#00f"/>"##),
            1,
        );
        nas.add_file("clear.png", &clear_png(), 1);
        for (kind, name, corner) in [
            ("lautta-file", "clear.svg", LIGHT),
            ("lautta-file", "full.svg", 0xff00_00ff),
            ("lautta-file", "clear.png", CLEAR),
            ("lautta-thumb", "clear.svg", CLEAR),
        ] {
            let query = if kind == "lautta-thumb" { "?size=64" } else { "" };
            let (e, _, _, pixel) =
                probe_corner(kind, &format!("lautta://nv-qt-clear/{name}{query}"), (64, 64));
            assert_eq!((e.as_str(), pixel), ("", corner), "{kind} {name}: {pixel:08x}");
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn providers_serve_remote_images() {
        own_process!();
        let core = test_core();
        let nas = MemoryProvider::default();
        nas.add_file("p/a.jpg", &test_jpeg(200, 100), 1);
        nas.add_file("p/rot.jpg", &with_orientation(&test_jpeg(40, 20), 6), 1);
        nas.add_file("p/big.jpg", &test_jpeg(400, 200), 1);
        nas.add_file("p/not.jpg", b"this is not an image", 1);
        nas.add_file("p/photo.jpg", &test_jpeg(800, 600), 1);
        nas.add_file("p/photo-rot.jpg", &with_orientation(&test_jpeg(800, 600), 6), 1);
        nas.add_file("p/photo.png", &test_image(800, 600, "PNG"), 1);
        let thumb = test_jpeg(40, 30);
        nas.add_file("p/cam.jpg", &with_exif(&test_jpeg(800, 600), 6, Some(&thumb)), 1);
        let loc = Location::remote(
            "nv-qt-images",
            LocationKind::Server {
                provider: "sftp".into(),
            },
            "NAS",
            None,
        );
        core.locations.register(loc, Arc::new(nas.clone()));

        let (e, w, h) = probe(
            "lautta-thumb",
            "lautta://nv-qt-images/p/a.jpg?size=64&cached=1",
            (0, 0),
        );
        assert_eq!((w, h), (-1, -1), "none cached yet: {e}");
        assert!(e.starts_with("NotFound"), "{e}");

        let (e, w, h) = probe("lautta-thumb", "lautta://nv-qt-images/p/a.jpg?size=64", (0, 0));
        assert_eq!(
            (e.as_str(), w, h),
            ("", 192, 96),
            "thumbnail at the size covering the request"
        );
        let (e, w, h) = probe("lautta-thumb", "lautta://nv-qt-images/p/a.jpg?size=64", (64, 64));
        assert_eq!(
            (e.as_str(), w, h),
            ("", 128, 64),
            "a wide photo is as high as its tile"
        );
        let (e, w, h) = probe("lautta-thumb", "lautta://nv-qt-images/p/a.jpg?size=64", (32, 32));
        assert_eq!((e.as_str(), w, h), ("", 64, 32), "and no larger than that");
        let (e, w, h) = probe(
            "lautta-thumb",
            "lautta://nv-qt-images/p/rot.jpg?size=16",
            (16, 16),
        );
        assert_eq!(
            (e.as_str(), w, h),
            ("", 16, 32),
            "a tall photo is as wide as its tile"
        );
        let (e, w, h) = probe("lautta-thumb", "lautta://nv-qt-images/p/a.jpg?size=64", (20, 60));
        assert_eq!((e.as_str(), w, h), ("", 120, 60), "a tall cover is filled too");
        let (e, w, h) = probe(
            "lautta-thumb",
            "lautta://nv-qt-images/p/a.jpg?size=64",
            (100, 100),
        );
        assert_eq!((e.as_str(), w, h), ("", 192, 96), "never scaled up");
        let (e, w, h) = probe(
            "lautta-thumb",
            "lautta://nv-qt-images/p/a.jpg?size=1024&cached=1",
            (0, 0),
        );
        assert_eq!((e.as_str(), w, h), ("", 192, 96), "largest cached one");

        let (e, w, h) = probe("lautta-file", "lautta://nv-qt-images/p/a.jpg", (0, 0));
        assert_eq!((e.as_str(), w, h), ("", 200, 100), "full image");

        let (e, w, h) = probe("lautta-file", "lautta://nv-qt-images/p/rot.jpg", (0, 0));
        assert_eq!((e.as_str(), w, h), ("", 20, 40), "EXIF orientation applied");

        let (e, w, h) = probe("lautta-file", "lautta://nv-qt-images/p/big.jpg", (100, 100));
        assert_eq!(
            (e.as_str(), w, h),
            ("", 100, 50),
            "scaled down to the request, aspect kept"
        );

        let (e, w, h) = probe("lautta-file", "lautta://nv-qt-images/p/big.jpg", (4000, 4000));
        assert_eq!((e.as_str(), w, h), ("", 400, 200), "never scaled up");
        let (e, w, h) = probe("lautta-file", "lautta://nv-qt-images/p/big.jpg", (100, 0));
        assert_eq!((e.as_str(), w, h), ("", 100, 50), "width alone: fit to it");

        let (e, w, h) = probe("lautta-file", "lautta://nv-qt-images/p/photo.jpg", (108, 228));
        assert_eq!(
            (e.as_str(), w, h),
            ("", 200, 150),
            "JPEG at the quarter step covering it"
        );
        let (e, w, h) = probe("lautta-file", "lautta://nv-qt-images/p/photo-rot.jpg", (108, 228));
        assert_eq!((e.as_str(), w, h), ("", 150, 200), "step, then turned upright");
        let (e, w, h) = probe("lautta-file", "lautta://nv-qt-images/p/photo.png", (108, 228));
        assert_eq!((e.as_str(), w, h), ("", 144, 108), "other formats at the fit");

        let (e, w, h) = probe(
            "lautta-thumb",
            "lautta://nv-qt-images/p/cam.jpg?size=1024&embedded=1",
            (0, 0),
        );
        assert_eq!(
            (e.as_str(), w, h),
            ("", 30, 40),
            "embedded thumbnail, turned upright"
        );
        let (e, w, h) = probe(
            "lautta-thumb",
            "lautta://nv-qt-images/p/photo-rot.jpg?size=1024&embedded=1",
            (0, 0),
        );
        assert_eq!(
            (e.as_str(), w, h),
            ("", 192, 256),
            "no camera thumbnail: the upright shape"
        );

        let (e, ..) = probe("lautta-file", "lautta://nv-qt-images/p/missing.jpg", (0, 0));
        assert!(e.starts_with("NotFound"), "{e}");
        let (e, ..) = probe("lautta-file", "lautta://nv-qt-images/p/not.jpg", (0, 0));
        assert!(!e.is_empty() && !e.starts_with("timeout"), "{e}");
        let (e, ..) = probe("lautta-thumb", "lautta://nv-qt-images/p/a.jpg", (0, 0));
        assert!(e.contains("bad thumbnail id"), "{e}");
        let (e, ..) = probe("lautta-file", "garbage", (0, 0));
        assert!(e.contains("bad image id"), "{e}");

        let at_limit = nested_svg(lautta_core::preview::svg::MAX_SVG_DEPTH);
        nas.add_file("p/at-limit.svg", &at_limit, 1);
        nas.add_file("p/deep.svg", &nested_svg(100_000), 1);
        let (e, w, h) = probe("lautta-file", "lautta://nv-qt-images/p/at-limit.svg", (0, 0));
        assert_eq!(
            (e.as_str(), w, h),
            ("", 400, 200),
            "an SVG nested up to the limit is drawn"
        );
        let (e, w, h) = probe(
            "lautta-thumb",
            "lautta://nv-qt-images/p/at-limit.svg?size=64",
            (64, 64),
        );
        assert_eq!(
            (e.as_str(), w, h),
            ("", 64, 32),
            "its thumbnail is drawn at the item's size"
        );
        let refused = "Unsupported: image nested too deeply to show";
        let (e, ..) = probe("lautta-file", "lautta://nv-qt-images/p/deep.svg", (0, 0));
        assert_eq!(e, refused, "100000 nested groups are refused, not given to Qt");
        let (e, ..) = probe(
            "lautta-thumb",
            "lautta://nv-qt-images/p/deep.svg?size=64",
            (64, 64),
        );
        assert_eq!(e, refused, "and get no thumbnail");
        let mut huge = vec![b' '; usize::try_from(lautta_core::thumbs::MAX_SVG_THUMB_BYTES).unwrap()];
        huge.extend(nested_svg(1));
        nas.add_file("p/huge.svg", &huge, 1);
        let (e, ..) = probe(
            "lautta-thumb",
            "lautta://nv-qt-images/p/huge.svg?size=64",
            (64, 64),
        );
        assert!(e.ends_with("too large for a thumbnail"), "{e}");

        let mut laughs = String::from("<!DOCTYPE svg [ <!ENTITY l0 \"lol\">");
        for n in 1..=6 {
            write!(
                laughs,
                "<!ENTITY l{n} \"{}\">",
                format!("&l{};", n - 1).repeat(10)
            )
            .ok();
        }
        laughs.push_str(
            r#"]><svg xmlns="http://www.w3.org/2000/svg" width="400" height="200"><text>&l6;</text></svg>"#,
        );
        let mut bomb = String::from(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="9" height="9"><defs><circle id="l0" r="1"/>"#,
        );
        for n in 1..=9 {
            write!(
                bomb,
                "<g id=\"l{n}\">{}</g>",
                format!("<use xlink:href=\"#l{}\"/>", n - 1).repeat(10)
            )
            .ok();
        }
        bomb.push_str(r##"</defs><use xlink:href="#l9"/></svg>"##);
        nas.add_file("p/laughs.svg", laughs.as_bytes(), 1);
        nas.add_file("p/bomb.svg", bomb.as_bytes(), 1);
        for (scheme, uri) in [
            ("lautta-file", "lautta://nv-qt-images/p/laughs.svg"),
            ("lautta-thumb", "lautta://nv-qt-images/p/laughs.svg?size=64"),
            ("lautta-file", "lautta://nv-qt-images/p/bomb.svg"),
            ("lautta-thumb", "lautta://nv-qt-images/p/bomb.svg?size=64"),
        ] {
            let (e, ..) = probe(scheme, uri, (64, 64));
            assert_eq!(e, "Unsupported: image too complex to show", "{uri}");
        }

        nas.add_file(
            "p/two.pdf",
            &lautta_pdf::sample::build(&[
                lautta_pdf::sample::page(100, 200, lautta_pdf::sample::RED_SQUARE),
                lautta_pdf::sample::page(300, 150, ""),
            ]),
            1,
        );
        nas.add_file("p/fake.pdf", b"not a pdf", 1);
        let two = lautta_core::Uri::parse("lautta://nv-qt-images/p/two.pdf").unwrap();
        let open = handle().block_on(core.open_pdf(&two, None)).unwrap();
        let (e, w, h) = probe("lautta-pdf", "lautta://nv-qt-images/p/two.pdf?page=0", (50, 0));
        assert_eq!((e.as_str(), w, h), ("", 50, 100), "page at the asked width");
        let (e, w, h) = probe("lautta-pdf", "lautta://nv-qt-images/p/two.pdf?page=1", (0, 0));
        assert_eq!(
            (e.as_str(), w, h),
            ("", 1080, 540),
            "the default width without a request"
        );
        let (e, ..) = probe("lautta-pdf", "lautta://nv-qt-images/p/two.pdf?page=2", (50, 0));
        assert_eq!(e, "no such page");
        let (e, ..) = probe("lautta-pdf", "lautta://nv-qt-images/p/fake.pdf?page=0", (50, 0));
        assert_eq!(e, "Canceled: ", "a PDF not open is not read");
        let (e, ..) = probe("lautta-pdf", "lautta://nv-qt-images/p/two.pdf", (50, 0));
        assert_eq!(e, "bad page id");
        let (e, w, h) = probe(
            "lautta-pdf-thumb",
            "lautta://nv-qt-images/p/two.pdf?page=0",
            (120, 0),
        );
        assert_eq!(
            (e.as_str(), w, h),
            ("", 90, 180),
            "page thumbnail fits a tile 1.5 times as tall as wide"
        );
        let (e, w, h) = probe(
            "lautta-pdf-thumb",
            "lautta://nv-qt-images/p/two.pdf?page=1",
            (0, 0),
        );
        assert_eq!(
            (e.as_str(), w, h),
            ("", 400, 200),
            "the thumbnail cap without a request"
        );
        let (e, ..) = probe(
            "lautta-pdf-thumb",
            "lautta://nv-qt-images/p/two.pdf?page=2",
            (50, 0),
        );
        assert_eq!(e, "no such page");
        let (e, ..) = probe("lautta-pdf-thumb", "lautta://nv-qt-images/p/two.pdf", (50, 0));
        assert_eq!(e, "bad page id");
        drop(open);
        let (e, ..) = probe("lautta-pdf", "lautta://nv-qt-images/p/two.pdf?page=0", (50, 0));
        assert_eq!(e, "Canceled: ", "closed");

        let (e, w, h) = probe(
            "lautta-thumb",
            "lautta://nv-qt-images/p/two.pdf?size=64",
            (64, 64),
        );
        assert_eq!((e.as_str(), w, h), ("", 64, 64), "first page as wide as asked");
        let (e, ..) = probe("lautta-thumb", "lautta://nv-qt-images/p/fake.pdf?size=64", (0, 0));
        assert!(e.contains("not a readable PDF"), "{e}");

        nas.add_file("m/song.mp3", &mp3_with_cover(&test_jpeg(300, 300)), 1);
        let (e, w, h) = probe(
            "lautta-cover",
            "lautta://nv-qt-images/m/song.mp3?size=200",
            (0, 0),
        );
        assert_eq!(
            (e.as_str(), w, h),
            ("", 256, 256),
            "cover at the size covering the request"
        );
        let (e, w, h) = probe(
            "lautta-cover",
            "lautta://nv-qt-images/m/song.mp3?size=200&glow=1",
            (0, 0),
        );
        assert_eq!((e.as_str(), w, h), ("", 48, 48), "glow");
        let (e, w, h) = probe("lautta-thumb", "lautta://nv-qt-images/m/song.mp3?size=64", (0, 0));
        assert_eq!((e.as_str(), w, h), ("", 128, 128), "audio thumbnail");
        let (e, ..) = probe("lautta-cover", "lautta://nv-qt-images/p/a.jpg?size=64", (0, 0));
        assert!(e.starts_with("Unsupported"), "covers only for audio: {e}");
        let (e, ..) = probe("lautta-cover", "lautta://nv-qt-images/m/song.mp3&glow=1", (0, 0));
        assert!(e.contains("bad thumbnail id"), "{e}");
    }

    fn mp3_with_cover(jpeg: &[u8]) -> Vec<u8> {
        let safe = |n: usize| {
            [
                ((n >> 21) & 0x7F).to_u8(),
                ((n >> 14) & 0x7F).to_u8(),
                ((n >> 7) & 0x7F).to_u8(),
                (n & 0x7F).to_u8(),
            ]
        };
        let mut body = b"\x03image/jpeg\0\x03\0".to_vec();
        body.extend_from_slice(jpeg);
        let mut frame = b"APIC".to_vec();
        frame.extend_from_slice(&safe(body.len()));
        frame.extend_from_slice(&[0, 0]);
        frame.extend_from_slice(&body);
        let mut out = b"ID3\x04\0\0".to_vec();
        out.extend_from_slice(&safe(frame.len()));
        out.extend_from_slice(&frame);
        for _ in 0..8 {
            out.extend_from_slice(&[0xff, 0xfb, 0x90, 0x64]);
            out.extend(std::iter::repeat_n(0u8, 413));
        }
        out
    }

    cpp! {{
        static std::shared_ptr<LauttaImageState> *lauttaTestState()
        {
            return new std::shared_ptr<LauttaImageState>(std::make_shared<LauttaImageState>());
        }
    }}

    struct State(*mut c_void);

    impl State {
        fn new() -> Self {
            Self(cpp!(unsafe [] -> *mut c_void as "void*" { return lauttaTestState(); }))
        }

        fn reply(&self) -> Reply {
            let keep = self.0;
            Reply(
                cpp!(unsafe [keep as "std::shared_ptr<LauttaImageState>*"] -> *mut c_void as "void*" {
                    return new std::shared_ptr<LauttaImageState>(*keep);
                }),
            )
        }

        fn error(&self) -> String {
            let keep = self.0;
            cpp!(unsafe [keep as "std::shared_ptr<LauttaImageState>*"] -> QString as "QString" {
                return (*keep)->error;
            })
            .to_string()
        }

        fn owners(&self) -> i64 {
            let keep = self.0;
            cpp!(unsafe [keep as "std::shared_ptr<LauttaImageState>*"] -> i64 as "qint64" {
                return keep->use_count();
            })
        }
    }

    impl Drop for State {
        fn drop(&mut self) {
            let keep = self.0;
            cpp!(unsafe [keep as "std::shared_ptr<LauttaImageState>*"] { delete keep; });
        }
    }

    #[test]
    fn a_reply_dropped_unanswered_answers_canceled_and_frees_its_state() {
        own_process!();
        let state = State::new();
        drop(state.reply());
        assert_eq!((state.error(), state.owners()), ("canceled".to_owned(), 1));
    }

    #[test]
    fn a_request_that_fails_answers_with_its_error_and_leaves_no_canceller() {
        own_process!();
        let id = (1u64 << 61) + 7;
        cancellers()
            .get_or_insert_with(HashMap::new)
            .insert(id, Box::new(|| {}));
        let state = State::new();
        let e = Error::new(ErrorKind::PermissionDenied, "no way");
        finish_error(state.reply(), id, &e);
        assert_eq!(
            state.error(),
            format!("{}: no way", ErrorKind::PermissionDenied.name())
        );
        assert!(!cancellers().as_ref().is_some_and(|list| list.contains_key(&id)));
    }

    struct Flag(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[test]
    fn a_canceled_request_stops_its_work() {
        own_process!();
        let _core = test_core();
        let id = (1u64 << 61) + 9;
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Flag(Arc::clone(&stopped));
        spawn_cancellable(id, async move {
            let _flag = flag;
            std::future::pending::<()>().await;
        });
        cancel(id);
        crate::wait::eventually_blocking("work stopped", || {
            stopped.load(std::sync::atomic::Ordering::Relaxed)
        });
        assert!(!cancellers().as_ref().is_some_and(|list| list.contains_key(&id)));
    }

    #[test]
    fn closing_the_gallery_forgets_the_images_it_showed() {
        own_process!();
        let core = test_core();
        let nas = MemoryProvider::default();
        nas.add_file("p/a.jpg", b"first", 1);
        let loc = Location::remote(
            "nv-qt-gallery",
            LocationKind::Server {
                provider: "sftp".into(),
            },
            "NAS",
            None,
        );
        core.locations.register(loc, Arc::new(nas.clone()));
        let uri = lautta_core::Uri::parse("lautta://nv-qt-gallery/p/a.jpg").unwrap();
        let shown = |core: &lautta_core::app::Core| handle().block_on(core.full_image(&uri)).unwrap().bytes;
        assert_eq!(shown(&core).as_slice(), b"first");
        nas.add_file("p/a.jpg", b"again", 1);
        assert_eq!(shown(&core).as_slice(), b"first", "shown once: kept");
        drop(GalleryListModel::default());
        assert_eq!(shown(&core).as_slice(), b"again");
    }

    #[test]
    fn a_gallery_row_shows_its_size_or_none() {
        own_process!();
        let boxed = QObjectBox::new(GalleryListModel::default());
        let pinned = boxed.pinned();
        pinned.get_or_create_cpp_object();
        let mut model = pinned.borrow_mut();
        let item = |name: &str, size| GalleryItem {
            uri: lautta_core::Uri::parse(&format!("lautta://user-pictures/{name}")).unwrap(),
            name: name.into(),
            size,
            video: false,
            mime: "image/jpeg".into(),
        };
        model.replace(vec![item("a.jpg", Some(5)), item("b.jpg", None)]);
        let size = |i| model.data(model.row_index(i), ROLE_SIZE).to_qstring().to_string();
        assert_eq!((size(0), size(1)), ("5".to_owned(), "-1".to_owned()));
    }
}
