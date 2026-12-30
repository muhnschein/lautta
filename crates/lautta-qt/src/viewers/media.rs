// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{parse_uri, qstr, run_then};
use crate::runtime::{core, spawn_then};
use cpp::cpp;
use lautta_core::app_viewers::ReadAhead;
use lautta_core::error::{Error, ErrorKind, Result};
use lautta_core::num::Num as _;
use lautta_core::org::recents::RecentKind;
use lautta_core::preview::boxes::boxes_of;
use lautta_core::provider::ReadHandle;
use qmetaobject::prelude::*;
use qmetaobject::{qml_register_type, QPointer};
use std::mem::ManuallyDrop;
use std::os::raw::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub fn register() {
    qml_register_type::<MediaSource>(&crate::qml_uri(), 1, 0, &crate::cstr("MediaSource"));
}

const POLL: Duration = Duration::from_millis(250);
const START_LIMIT: Duration = Duration::from_secs(10);
const POLLS_AFTER_WAKE: u32 = 4;

cpp! {{
    #include <QtMultimedia/QMediaPlayer>
    #include <QtMultimedia/QMediaContent>
    #include <QtMultimedia/QMediaPlayerControl>
    #include <QtMultimedia/QMediaService>
    #include <QtCore/QCoreApplication>
    #include <QtCore/QEvent>
    #include <QtCore/QIODevice>
    #include <QtCore/QMetaProperty>
    #include <QtCore/QPointer>
    #include <QtCore/QTimer>
    #include <QtCore/QVariant>
    #include <QtQml/QQmlEngine>
    #include <QtQuick/QQuickItem>
    #include <chrono>
    #include <condition_variable>
    #include <mutex>
    #include <thread>

    class LauttaMediaDevice : public QIODevice {
    public:
        LauttaMediaDevice(void *ctx, qint64 size) : m_ctx(ctx), m_size(size)
        {
            open(QIODevice::ReadOnly | QIODevice::Unbuffered);
        }
        ~LauttaMediaDevice() override
        {
            void *ctx = m_ctx;
            rust!(Lautta_media_release [ctx: *mut c_void as "void*"] { release_reader(ctx); });
        }
        bool isSequential() const override { return false; }
        qint64 size() const override { return m_size; }
        bool seek(qint64 pos) override
        {
            m_held = false;
            return QIODevice::seek(pos);
        }
        void hold() { m_held = true; }
        void end()
        {
            close();
            std::this_thread::sleep_for(std::chrono::milliseconds(5));
            emit destroyed(this);
        }
        void *context() const { return m_ctx; }
        void releaseLater() { QCoreApplication::postEvent(this, new QEvent(releaseEvent())); }
        bool held() const { return m_held; }

        static QEvent::Type releaseEvent()
        {
            static const int type = QEvent::registerEventType();
            return static_cast<QEvent::Type>(type);
        }

    protected:
        bool event(QEvent *e) override
        {
            if (e->type() != releaseEvent())
                return QIODevice::event(e);
            m_held = false;
            return true;
        }

        qint64 readData(char *data, qint64 maxlen) override
        {
            if (m_held)
                return 0;
            const qint64 off = pos();
            if (off >= m_size)
                return 0;
            const qint64 want = qMin(maxlen, m_size - off);
            void *ctx = m_ctx;
            void *device = this;
            return rust!(Lautta_media_read [ctx: *mut c_void as "void*", device: *mut c_void as "void*",
                                            off: i64 as "qint64", data: *mut u8 as "char*",
                                            want: i64 as "qint64"]
                                           -> i64 as "qint64" { read_into(ctx, device, off, data, want) });
        }
        qint64 writeData(const char *, qint64) override { return -1; }

    private:
        void *m_ctx;
        qint64 m_size;
        bool m_held = false;
    };
}}

cpp! {{
    class LauttaPlayer : public QMediaPlayer {
    public:
        LauttaPlayer() : QMediaPlayer(nullptr, QMediaPlayer::StreamPlayback)
        {
            if (QMediaService *s = service())
                follow(s->requestControl<QMediaPlayerControl *>());
        }
        void follow(QMediaPlayerControl *control)
        {
            if (control)
                connect(control, &QMediaPlayerControl::error, this, &LauttaPlayer::controlFailed);
        }
        void controlFailed(int code)
        {
            if (code != QMediaPlayer::MediaIsPlaylist || refused != NoError)
                return;
            refused = code;
            QTimer::singleShot(0, this, [this]() {
                if (refused != NoError)
                    setMedia(QMediaContent());
            });
        }
        int failure() const { return refused != NoError ? refused : int(error()); }
        int refused = NoError;
    };

    struct LauttaMedia {
        LauttaPlayer *player = nullptr;
        LauttaMediaDevice *device = nullptr;
        QPointer<QTimer> ending;
        QMetaObject::Connection moved;
    };

    static LauttaMedia *lauttaMediaNew()
    {
        auto *m = new LauttaMedia;
        m->player = new LauttaPlayer;
        return m;
    }

    static QObject *lauttaAppSrc(QMediaPlayer *player)
    {
        if (QMediaService *service = player->service()) {
            for (QObject *o : service->findChildren<QObject *>()) {
                if (qstrcmp(o->metaObject()->className(), "QGstAppSrc") == 0)
                    return o;
            }
        }
        return nullptr;
    }

    static void lauttaEndStream(QObject *appSrc)
    {
        QMetaObject::invokeMethod(appSrc, "streamDestroyed", Qt::DirectConnection);
    }

    class LauttaStreamEnd {
    public:
        explicit LauttaStreamEnd(QObject *appSrc) : m_repeat([this, appSrc]() { repeat(appSrc); }) {}
        ~LauttaStreamEnd()
        {
            {
                std::lock_guard<std::mutex> lock(m_mutex);
                m_stopped = true;
            }
            m_changed.notify_one();
            m_repeat.join();
        }

    private:
        void repeat(QObject *appSrc)
        {
            std::unique_lock<std::mutex> lock(m_mutex);
            while (!m_changed.wait_for(lock, std::chrono::milliseconds(50), [this]() { return m_stopped; }))
                lauttaEndStream(appSrc);
        }

        std::mutex m_mutex;
        std::condition_variable m_changed;
        bool m_stopped = false;
        std::thread m_repeat;
    };

    template <typename Again, typename GiveUp>
    static QTimer *lauttaRepeat(QObject *owner, int times, Again again, GiveUp giveUp)
    {
        auto *repeat = new QTimer(owner);
        QObject::connect(repeat, &QTimer::timeout, owner, [repeat, times, again, giveUp]() mutable {
            const bool goesOn = again();
            if (goesOn && --times > 0)
                return;
            repeat->stop();
            repeat->deleteLater();
            if (goesOn)
                giveUp();
        });
        repeat->start(50);
        return repeat;
    }

    static void lauttaTakeFilmAway(QMediaPlayer *player, bool decoderMayHoldOn)
    {
        if (decoderMayHoldOn)
            return;
        LauttaStreamEnd end(lauttaAppSrc(player));
        player->setMedia(QMediaContent());
    }

    static QTimer *lauttaEndLoading(QMediaPlayer *player)
    {
        if (player->mediaStatus() != QMediaPlayer::LoadingMedia)
            return nullptr;
        return lauttaRepeat(player, 20, [player]() {
            QObject *appSrc = lauttaAppSrc(player);
            if (!appSrc || player->mediaStatus() != QMediaPlayer::LoadingMedia)
                return false;
            lauttaEndStream(appSrc);
            return true;
        }, [player]() {
            lauttaTakeFilmAway(player, rust!(Lautta_media_decoder [] -> bool as "bool" {
                Path::new(HARDWARE_DECODER).exists()
            }));
        });
    }

    static void lauttaMediaStop(LauttaMedia *m)
    {
        LauttaMediaDevice *device = m->device;
        m->device = nullptr;
        if (device)
            device->end();
        if (QObject *appSrc = device ? lauttaAppSrc(m->player) : nullptr) {
            LauttaStreamEnd end(appSrc);
            m->player->stop();
        } else {
            m->player->stop();
        }
        if (device)
            m->ending = lauttaEndLoading(m->player);
        delete device;
    }

    static void lauttaMediaStream(LauttaMedia *m, void *ctx, qint64 size)
    {
        lauttaMediaStop(m);
        delete m->ending;
        m->player->refused = QMediaPlayer::NoError;
        m->device = new LauttaMediaDevice(ctx, size);
        m->player->setMedia(QMediaContent(), m->device);
    }

    static void lauttaMediaSeek(LauttaMedia *m, qint64 ms)
    {
        if (!m->device) {
            m->player->setPosition(ms);
            return;
        }
        if (QObject *appSrc = lauttaAppSrc(m->player))
            QCoreApplication::sendPostedEvents(appSrc, QEvent::MetaCall);
        m->device->hold();
        m->player->setPosition(ms);
        m->device->releaseLater();
    }
}}

cpp! {{
    static void lauttaMediaFollow(LauttaMedia *m, QObject *source)
    {
        if (!source)
            return;
        m->moved = QObject::connect(m->player, &QMediaPlayer::stateChanged, source, [source]() {
            QMetaObject::invokeMethod(source, "playerMoved", Qt::QueuedConnection);
        });
    }

    static int lauttaEnumValue(const QVariant &v)
    {
        if (QMetaType::typeFlags(v.userType()) & QMetaType::IsEnumeration)
            return *static_cast<const int *>(v.constData());
        return v.toInt();
    }

    static bool lauttaKeepWhileLoading(QObject *source, QObject *obj)
    {
        if (!source || !obj)
            return false;
        const QMetaObject *meta = source->metaObject();
        int index = meta->indexOfProperty("mediaStatus");
        if (index < 0)
            index = meta->indexOfProperty("status");
        if (index < 0)
            return false;
        const QMetaProperty status = meta->property(index);
        if (lauttaEnumValue(status.read(source)) != QMediaPlayer::LoadingMedia)
            return false;
        QQmlEngine::setObjectOwnership(obj, QQmlEngine::CppOwnership);
        if (QQuickItem *item = qobject_cast<QQuickItem *>(obj))
            item->setParentItem(nullptr);
        obj->setParent(nullptr);
        const QMetaMethod drop = obj->metaObject()->method(obj->metaObject()->indexOfSlot("deleteLater()"));
        QObject::connect(source, status.notifySignal(), obj, drop);
        if (source != obj)
            QObject::connect(source, &QObject::destroyed, obj, &QObject::deleteLater);
        return true;
    }

    static void lauttaMediaFree(LauttaMedia *m)
    {
        QObject::disconnect(m->moved);
        lauttaMediaStop(m);
        if (!lauttaKeepWhileLoading(m->player, m->player)) {
            m->player->setMedia(QMediaContent());
            delete m->player;
        }
        delete m;
    }
}}

pub(crate) fn keep_while_loading(source: &QVariant, obj: &QVariant) -> bool {
    cpp!(unsafe [source as "const QVariant*", obj as "const QVariant*"] -> bool as "bool" {
        return lauttaKeepWhileLoading(qvariant_cast<QObject *>(*source), qvariant_cast<QObject *>(*obj));
    })
}

const HARDWARE_DECODER: &str = "/usr/lib64/gstreamer-1.0/libgstdroid.so";

type Playable = std::result::Result<Arc<ReadAhead>, &'static str>;

async fn playable(file: Arc<dyn ReadHandle>, hardware_decoder: &Path) -> Result<Playable> {
    let boxes = boxes_of(file.as_ref()).await?;
    if boxes.nested_too_deeply {
        return Ok(Err("media nested too deeply to play"));
    }
    if boxes.h264_above_8_bit && hardware_decoder.exists() {
        return Ok(Err(
            "H.264 with more than 8 bit per colour is beyond this device's decoder",
        ));
    }
    Ok(Ok(Arc::new(ReadAhead::new(file)?)))
}

struct Answer {
    offset: u64,
    want: usize,
    data: Vec<u8>,
}

struct MediaRead {
    reader: Arc<ReadAhead>,
    asked: AtomicU64,
    answer: Mutex<Option<Answer>>,
}

impl MediaRead {
    fn keep(&self, answer: Option<Answer>) -> Option<Answer> {
        let mut kept = self.answer.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::replace(&mut kept, answer)
    }

    fn data(&self, offset: u64, want: usize) -> Option<Vec<u8>> {
        self.keep(None)
            .filter(|a| a.offset == offset && a.want >= want)
            .map(|a| a.data)
            .or_else(|| self.reader.cached(offset, want))
    }

    fn waits_for(&self) -> Option<u64> {
        Some(self.asked.load(Ordering::Relaxed)).filter(|off| *off != NOT_ASKED)
    }
}

const NOT_ASKED: u64 = u64::MAX;

fn reader_ptr(r: Arc<ReadAhead>) -> *mut c_void {
    Arc::into_raw(Arc::new(MediaRead {
        reader: r,
        asked: AtomicU64::new(NOT_ASKED),
        answer: Mutex::default(),
    })) as *mut c_void
}

fn release_reader(ctx: *mut c_void) {
    // SAFETY: `ctx` comes from `reader_ptr`, and the C++ side releases it once.
    drop(unsafe { Arc::from_raw(ctx as *const MediaRead) });
}

fn read_of<'a>(ctx: *mut c_void) -> &'a MediaRead {
    // SAFETY: `ctx` comes from `reader_ptr`, and the C++ side keeps it until it calls `release_reader`.
    unsafe { &*(ctx as *const MediaRead) }
}

fn read_into(ctx: *mut c_void, device: *mut c_void, off: i64, buf: *mut u8, want: i64) -> i64 {
    // SAFETY: `ctx` comes from `reader_ptr` and is still held; `ManuallyDrop` leaves that count alone.
    let read = ManuallyDrop::new(unsafe { Arc::from_raw(ctx as *const MediaRead) });
    let (Ok(off), Ok(want)) = (u64::try_from(off), usize::try_from(want)) else {
        return -1;
    };
    if let Some(e) = read.reader.failure() {
        log::debug!("media read failed: {e}");
        return -1;
    }
    if let Some(data) = read.data(off, want) {
        let n = data.len().min(want);
        // SAFETY: `buf` has room for `want` bytes, and `n` is at most `want`.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buf, n) };
        return i64::try_from(n).unwrap_or(-1);
    }
    if read.asked.swap(off, Ordering::Relaxed) == off {
        return 0;
    }
    let reader = Arc::clone(&read.reader);
    let read = Arc::downgrade(&read);
    let device = device as usize;
    spawn_then(async move { reader.read(off, want).await.ok() }, move |data| {
        let Some(read) = read.upgrade() else {
            return;
        };
        read.asked
            .compare_exchange(off, NOT_ASKED, Ordering::Relaxed, Ordering::Relaxed)
            .ok();
        if data.as_ref().is_some_and(Vec::is_empty) {
            return;
        }
        read.keep(data.map(|data| Answer {
            offset: off,
            want,
            data,
        }));
        let device = device as *mut c_void;
        cpp!(unsafe [device as "LauttaMediaDevice*"] { emit device->readyRead(); });
    });
    0
}

const FORMAT_ERROR: i32 = 2;
const LOADING_MEDIA: i32 = 2;
const MEDIA_IS_PLAYLIST: i32 = 6;

fn plays_in_part(code: i32, status: i32) -> bool {
    code == FORMAT_ERROR && (3..=7).contains(&status)
}

#[must_use]
pub fn error_kind(code: i32, status: i32) -> &'static str {
    match code {
        0 => "",
        _ if plays_in_part(code, status) => "PartlyPlayable",
        FORMAT_ERROR if status == LOADING_MEDIA => "",
        1 | 2 | 5 | MEDIA_IS_PLAYLIST => "NotPlayable",
        3 => "ConnectionLost",
        4 => "PermissionDenied",
        _ => "Internal",
    }
}

#[must_use]
pub fn state_name(code: i32) -> &'static str {
    match code {
        1 => "playing",
        2 => "paused",
        _ => "stopped",
    }
}

fn waits_for_playback(opened: bool, state: &str) -> bool {
    opened && state == "stopped"
}

fn due_seek(pending: &mut Option<i64>, state: &str, before: i64, now: i64) -> Option<i64> {
    if state == "playing" && now > before {
        pending.take()
    } else {
        None
    }
}

const STALLED: i32 = 4;
const BUFFERING: i32 = 5;
const END_OF_MEDIA: i32 = 7;

fn stuck_at_start(state: &str, position: i64, duration: i64, status: i32) -> bool {
    state == "playing" && position <= 0 && duration <= 0 && !matches!(status, STALLED | BUFFERING)
}

fn stuck_polls(before: u32, stuck: bool, same_read: bool) -> u32 {
    match (stuck, same_read) {
        (false, _) => 0,
        (true, true) => before,
        (true, false) => before.saturating_add(1),
    }
}

fn gives_up_after(polls: u32) -> bool {
    POLL.saturating_mul(polls) >= START_LIMIT
}

fn keeps_polling(loading: bool, state: &str, waits_to_play: bool, polls_left: u32) -> bool {
    loading || state == "playing" || waits_to_play || polls_left > 0
}

struct PlayerReading {
    state: i32,
    position: i64,
    duration: i64,
    code: i32,
    status: i32,
}

#[derive(QObject, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct MediaSource {
    base: qt_base_class!(trait QObject),
    uri: qt_property!(QString; WRITE setUri NOTIFY uriChanged),
    uriChanged: qt_signal!(),
    mediaObject: qt_property!(QVariant; READ getMediaObject NOTIFY mediaObjectChanged),
    mediaObjectChanged: qt_signal!(),
    state: qt_property!(QString; NOTIFY changed),
    playing: qt_property!(bool; NOTIFY changed),
    position: qt_property!(f64; NOTIFY changed),
    duration: qt_property!(f64; NOTIFY changed),
    loading: qt_property!(bool; NOTIFY changed),
    local: qt_property!(bool; NOTIFY changed),
    errorKind: qt_property!(QString; NOTIFY changed),
    errorMessage: qt_property!(QString; NOTIFY changed),
    canRetry: qt_property!(bool; READ getCanRetry NOTIFY changed),
    suspended: qt_property!(bool; WRITE setSuspended NOTIFY changed),
    changed: qt_signal!(),

    play: qt_method!(fn(&mut self)),
    pause: qt_method!(fn(&mut self)),
    stop: qt_method!(fn(&mut self)),
    seek: qt_method!(fn(&mut self, ms: f64)),
    playerMoved: qt_method!(fn(&mut self)),
    playerErrorKind: qt_method!(fn(&self, code: i32, status: i32) -> QString),

    media: usize,
    want_play: bool,
    goes_on: bool,
    opened: bool,
    seek_once_playing: Option<i64>,
    player_position: i64,
    stuck_polls: u32,
    waited_for: Option<u64>,
    polling: bool,
    polls_left: u32,
    generation: u64,
}

lautta_core::opaque_debug!(MediaSource);

#[allow(clippy::unused_self)]
impl MediaSource {
    fn player_ptr(&self) -> *mut c_void {
        self.media as *mut c_void
    }

    fn getMediaObject(&self) -> QVariant {
        let m = self.player_ptr();
        if m.is_null() {
            return QVariant::default();
        }
        cpp!(unsafe [m as "LauttaMedia*"] -> QVariant as "QVariant" {
            return QVariant::fromValue(static_cast<QObject *>(m->player));
        })
    }

    fn player_info(&self, what: i32) -> i64 {
        let m = self.player_ptr();
        if m.is_null() {
            return 0;
        }
        cpp!(unsafe [m as "LauttaMedia*", what as "int"] -> i64 as "qint64" {
            switch (what) {
            case 0: return m->player->position();
            case 1: return m->player->duration();
            case 2: return m->player->state();
            case 3: return m->player->failure();
            default: return m->player->mediaStatus();
            }
        })
    }

    fn player_error_text(&self) -> QString {
        let m = self.player_ptr();
        cpp!(unsafe [m as "LauttaMedia*"] -> QString as "QString" { return m->player->errorString(); })
    }

    fn ensure_player(&mut self) {
        if self.media == 0 {
            let m = cpp!(unsafe [] -> *mut c_void as "LauttaMedia*" { return lauttaMediaNew(); });
            self.media = m as usize;
            let source = self.get_cpp_object();
            cpp!(unsafe [m as "LauttaMedia*", source as "QObject*"] { lauttaMediaFollow(m, source); });
            self.mediaObjectChanged();
        }
    }

    fn wake(&mut self) {
        self.polls_left = POLLS_AFTER_WAKE;
        if self.media != 0 && !self.polling {
            self.polling = true;
            self.schedule_poll();
        }
    }

    fn playerMoved(&mut self) {
        self.wake();
    }

    fn should_poll(&self) -> bool {
        let waits_to_play = self.want_play && !self.opened && self.errorKind.is_empty();
        self.media != 0
            && keeps_polling(
                self.loading,
                &self.state.to_string(),
                waits_to_play,
                self.polls_left,
            )
    }

    fn schedule_poll(&self) {
        let ptr = QPointer::from(self);
        crate::timer::single_shot(POLL, move || {
            if let Some(me) = ptr.as_pinned() {
                let mut me = me.borrow_mut();
                me.poll();
                if me.should_poll() {
                    me.schedule_poll();
                } else {
                    me.polling = false;
                }
            }
        });
    }

    fn poll(&mut self) {
        if self.media == 0 {
            return;
        }
        let reading = PlayerReading {
            state: i32::try_from(self.player_info(2)).unwrap_or(0),
            position: self.player_info(0),
            duration: self.player_info(1),
            code: i32::try_from(self.player_info(3)).unwrap_or(0),
            status: i32::try_from(self.player_info(4)).unwrap_or(0),
        };
        self.apply_poll(&reading);
    }

    #[allow(clippy::float_cmp)]
    fn apply_poll(&mut self, reading: &PlayerReading) {
        self.polls_left = self.polls_left.saturating_sub(1);
        let state = state_name(reading.state);
        let before = self.player_position;
        self.player_position = reading.position;
        if let Some(ms) = due_seek(&mut self.seek_once_playing, state, before, self.player_position) {
            self.seek_player(ms);
        }
        let position = self.seek_once_playing.unwrap_or(self.player_position).to_f64();
        let duration = reading.duration.to_f64();
        let (code, status) = (reading.code, reading.status);
        let mut changed = position != self.position || duration != self.duration;
        changed |= state != self.state.to_string();
        self.position = position;
        self.duration = duration;
        self.state = qstr(state);
        self.playing = state == "playing";
        if self.opened && state == "stopped" && status == END_OF_MEDIA {
            self.want_play = false;
        }
        let stuck = self.opened && stuck_at_start(state, self.player_position, duration.to_i64(), status);
        let waits_for = self.current_read().and_then(MediaRead::waits_for);
        let same_read = waits_for.is_some() && waits_for == self.waited_for;
        self.waited_for = waits_for;
        self.stuck_polls = stuck_polls(self.stuck_polls, stuck, same_read);
        if let Some(e) = self.opened.then(|| self.read_failure()).flatten() {
            changed |= self.read_failed(&e);
        } else if code != 0 && self.opened {
            changed |= self.player_failed(code, status);
        } else if gives_up_after(self.stuck_polls) && self.errorKind.is_empty() {
            changed |= self.never_started();
        }
        if changed {
            self.changed();
        }
    }

    fn never_started(&mut self) -> bool {
        self.stop();
        self.errorKind = qstr("NotPlayable");
        self.errorMessage = QString::default();
        true
    }

    fn player_failed(&mut self, code: i32, status: i32) -> bool {
        let kind = qstr(error_kind(code, status));
        if kind == self.errorKind {
            return false;
        }
        self.errorKind = kind;
        self.errorMessage = self.player_error_text();
        true
    }

    fn current_read(&self) -> Option<&MediaRead> {
        let m = self.player_ptr();
        if m.is_null() {
            return None;
        }
        let ctx = cpp!(unsafe [m as "LauttaMedia*"] -> *mut c_void as "void*" {
            return m->device ? m->device->context() : nullptr;
        });
        if ctx.is_null() {
            return None;
        }
        Some(read_of(ctx))
    }

    fn read_failure(&self) -> Option<Error> {
        self.current_read()?.reader.failure()
    }

    fn read_failed(&mut self, e: &Error) -> bool {
        let kind = qstr(e.kind.name());
        if kind == self.errorKind {
            return false;
        }
        self.errorKind = kind;
        self.errorMessage = qstr(&e.message);
        self.seek_once_playing = Some(self.position.to_i64()).filter(|ms| *ms > 0);
        self.stop();
        true
    }

    fn getCanRetry(&self) -> bool {
        ErrorKind::from_name(&self.errorKind.to_string()).is_transient()
    }

    fn open_again(&mut self) {
        self.opened = false;
        self.errorKind = QString::default();
        self.errorMessage = QString::default();
        self.open();
    }

    fn playerErrorKind(&self, code: i32, status: i32) -> QString {
        qstr(error_kind(code, status))
    }

    fn setUri(&mut self, value: QString) {
        if self.uri == value {
            return;
        }
        self.uri = value;
        self.uriChanged();
        self.generation = self.generation.saturating_add(1);
        self.opened = false;
        self.seek_once_playing = None;
        self.position = 0.0;
        self.duration = 0.0;
        self.local = false;
        self.errorKind = QString::default();
        self.errorMessage = QString::default();
        self.loading = false;
        if parse_uri(&self.uri).is_none() {
            self.changed();
            return;
        }
        self.ensure_player();
        self.open();
        self.wake();
    }

    fn open(&mut self) {
        let (Some(core), Some(uri)) = (core(), parse_uri(&self.uri)) else {
            return;
        };
        self.local = core.locations.to_local_path(&uri).is_some();
        self.loading = true;
        self.changed();
        let gen = self.generation;
        run_then(
            self,
            async move {
                let reader = playable(core.open_reader(&uri).await?, Path::new(HARDWARE_DECODER)).await?;
                core.note_viewed(&uri, RecentKind::Previewed);
                Ok(reader)
            },
            move |me, res| {
                if me.generation != gen {
                    return;
                }
                me.loading = false;
                me.opened_with(res);
                me.changed();
            },
        );
    }

    fn attach(&mut self, reader: Arc<ReadAhead>) {
        let size = i64::try_from(reader.size()).unwrap_or(i64::MAX);
        let ctx = reader_ptr(reader);
        let m = self.player_ptr();
        cpp!(unsafe [m as "LauttaMedia*", ctx as "void*", size as "qint64"] {
            lauttaMediaStream(m, ctx, size);
        });
        self.opened = true;
        if self.want_play {
            self.play();
        }
        self.wake();
    }

    fn opened_with(&mut self, res: Result<Playable>) {
        match res {
            Ok(Ok(reader)) => {
                self.errorKind = QString::default();
                self.errorMessage = QString::default();
                self.attach(reader);
            }
            Ok(Err(why)) => {
                self.errorKind = qstr("NotPlayable");
                self.errorMessage = qstr(why);
            }
            Err(e) => {
                self.errorKind = qstr(e.kind.name());
                self.errorMessage = qstr(&e.message);
            }
        }
    }

    fn play(&mut self) {
        if let Some(e) = self.opened.then(|| self.read_failure()).flatten() {
            self.read_failed(&e);
        }
        self.want_play = true;
        if self.getCanRetry() {
            self.open_again();
        } else if self.media != 0 && self.opened {
            let m = self.player_ptr();
            cpp!(unsafe [m as "LauttaMedia*"] { m->player->play(); });
        }
        self.wake();
    }

    fn pause(&mut self) {
        self.want_play = false;
        if self.media != 0 {
            let m = self.player_ptr();
            cpp!(unsafe [m as "LauttaMedia*"] {
                if (m->device)
                    m->player->pause();
            });
        }
        self.wake();
    }

    fn setSuspended(&mut self, on: bool) {
        if self.suspended == on {
            return;
        }
        self.suspended = on;
        if on {
            self.goes_on =
                self.want_play && matches!(self.errorKind.to_string().as_str(), "" | "PartlyPlayable");
            if self.goes_on {
                self.pause();
            }
        } else if std::mem::take(&mut self.goes_on) {
            self.play();
        }
        self.changed();
    }

    fn stop(&mut self) {
        self.want_play = false;
        self.opened = false;
        if self.media != 0 {
            let m = self.player_ptr();
            cpp!(unsafe [m as "LauttaMedia*"] { lauttaMediaStop(m); });
        }
        self.wake();
    }

    fn seek(&mut self, ms: f64) {
        if self.media == 0 {
            return;
        }
        self.wake();
        let ms = ms.max(0.0).to_i64();
        if self.seek_once_playing.is_some()
            || self.getCanRetry()
            || waits_for_playback(self.opened, &self.state.to_string())
        {
            self.seek_once_playing = Some(ms);
            self.position = ms.to_f64();
            self.changed();
            return;
        }
        self.seek_player(ms);
    }

    fn seek_player(&self, ms: i64) {
        let m = self.player_ptr();
        cpp!(unsafe [m as "LauttaMedia*", ms as "qint64"] { lauttaMediaSeek(m, ms); });
    }
}

impl Drop for MediaSource {
    fn drop(&mut self) {
        if self.media != 0 {
            let m = self.player_ptr();
            cpp!(unsafe [m as "LauttaMedia*"] { lauttaMediaFree(m); });
        }
    }
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects, clippy::float_cmp)]
mod tests {
    use super::*;

    fn app() {
        static APP: std::sync::Once = std::sync::Once::new();
        APP.call_once(|| {
            cpp!(unsafe [] {
                static int argc = 1;
                static char name[] = "test";
                static char *argv[] = {name, nullptr};
                if (!QCoreApplication::instance())
                    new QCoreApplication(argc, argv);
            });
        });
    }

    fn new_device(ctx: *mut c_void, size: i64) -> *mut c_void {
        app();
        let device = cpp!(unsafe [ctx as "void*", size as "qint64"] -> *mut c_void as "LauttaMediaDevice*" {
            return new LauttaMediaDevice(ctx, size);
        });
        count_ready(device);
        device
    }

    fn count_ready(device: *mut c_void) {
        cpp!(unsafe [device as "LauttaMediaDevice*"] {
            QObject::connect(device, &QIODevice::readyRead, [device]() {
                device->setProperty("ready", device->property("ready").toInt() + 1);
            });
        });
    }

    fn read_at(device: *mut c_void, at: i64, max: usize) -> (i64, Vec<u8>) {
        let mut buf = vec![0u8; max];
        let data = buf.as_mut_ptr();
        let n = i64::try_from(max).unwrap();
        let got = cpp!(unsafe [device as "LauttaMediaDevice*", at as "qint64", data as "char*", n as "qint64"]
                        -> i64 as "qint64" {
            device->seek(at);
            return device->read(data, n);
        });
        buf.truncate(usize::try_from(got).unwrap_or(0));
        (got, buf)
    }

    fn wait_ready(device: *mut c_void, count: i32) -> bool {
        let give_up = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let ready = cpp!(unsafe [device as "LauttaMediaDevice*", count as "int"] -> bool as "bool" {
                QEventLoop loop;
                loop.processEvents(QEventLoop::AllEvents, 10);
                return device->property("ready").toInt() >= count;
            });
            if ready || std::time::Instant::now() > give_up {
                return ready;
            }
        }
    }

    fn free_device(device: *mut c_void) {
        cpp!(unsafe [device as "LauttaMediaDevice*"] { delete device; });
    }

    #[test]
    fn a_player_playing_at_zero_with_no_length_is_stuck_unless_it_buffers() {
        own_process!();
        assert!(stuck_at_start("playing", 0, -1, 2));
        assert!(stuck_at_start("playing", 0, 0, 6));
        assert!(!stuck_at_start("playing", 0, -1, STALLED));
        assert!(!stuck_at_start("playing", 0, -1, BUFFERING));
        assert!(!stuck_at_start("playing", 1, -1, 6), "moving");
        assert!(!stuck_at_start("playing", 0, 1, 6), "knows its length");
        assert!(!stuck_at_start("paused", 0, -1, 6));
        assert!(!stuck_at_start("stopped", 0, -1, 6));
    }

    #[test]
    fn the_player_is_watched_only_while_something_can_change() {
        own_process!();
        assert!(!keeps_polling(false, "paused", false, 0), "paused");
        assert!(!keeps_polling(false, "stopped", false, 0), "ended or stopped");
        assert!(keeps_polling(false, "playing", false, 0));
        assert!(keeps_polling(true, "stopped", false, 0), "loading");
        assert!(
            keeps_polling(false, "stopped", true, 0),
            "asked to play, not open yet"
        );
        assert!(
            keeps_polling(false, "paused", false, 1),
            "just after a tap or an open"
        );
    }

    #[test]
    fn a_stuck_player_is_given_up_after_ten_seconds_of_polls() {
        own_process!();
        let polls = u32::try_from(START_LIMIT.as_millis() / POLL.as_millis()).unwrap();
        assert!(!gives_up_after(polls - 1));
        assert!(gives_up_after(polls));
    }

    #[test]
    fn errors_map_to_app_kinds() {
        own_process!();
        assert_eq!(error_kind(0, 6), "");
        assert_eq!(error_kind(1, 8), "NotPlayable");
        assert_eq!(error_kind(2, 8), "NotPlayable");
        assert_eq!(error_kind(3, 8), "ConnectionLost");
        assert_eq!(error_kind(4, 8), "PermissionDenied");
        assert_eq!(error_kind(5, 8), "NotPlayable");
        assert_eq!(error_kind(9, 8), "Internal");
    }

    #[test]
    fn a_missing_decoder_while_the_rest_plays_is_not_a_failure() {
        own_process!();
        for status in [3, 4, 5, 6, 7] {
            assert_eq!(error_kind(2, status), "PartlyPlayable", "status {status}");
        }
        for status in [0, 1, 8] {
            assert_eq!(error_kind(2, status), "NotPlayable", "status {status}");
        }
        assert_eq!(error_kind(2, 2), "", "undecided while loading");
        assert_eq!(error_kind(1, 6), "NotPlayable", "only format errors play in part");
        assert_eq!(
            error_kind(3, 2),
            "ConnectionLost",
            "only format errors wait for loading"
        );
    }

    #[test]
    fn a_stream_seeks_only_while_its_pipeline_runs() {
        own_process!();
        assert!(waits_for_playback(true, "stopped"));
        assert!(!waits_for_playback(true, "playing"));
        assert!(!waits_for_playback(true, "paused"));
        assert!(!waits_for_playback(false, "stopped"));
        let mut pending = Some(15_000);
        assert_eq!(due_seek(&mut pending, "stopped", 0, 250), None);
        assert_eq!(due_seek(&mut pending, "paused", 0, 250), None);
        assert_eq!(due_seek(&mut pending, "playing", 30_000, 30_000), None);
        assert_eq!(due_seek(&mut pending, "playing", 30_000, 0), None);
        assert_eq!(due_seek(&mut pending, "playing", 0, 0), None);
        assert_eq!(pending, Some(15_000));
        assert_eq!(due_seek(&mut pending, "playing", 0, 1), Some(15_000));
        assert_eq!(pending, None);
        assert_eq!(due_seek(&mut pending, "playing", 0, 250), None);
    }

    #[test]
    fn a_stream_taken_for_a_playlist_is_not_playable() {
        own_process!();
        for status in [1, 2, 3, 6, 8] {
            assert_eq!(error_kind(6, status), "NotPlayable", "status {status}");
        }
    }

    #[test]
    fn the_player_reports_a_playlist_guess_of_its_current_stream_as_a_failure() {
        use lautta_core::provider::memory::MemoryProvider;

        use lautta_core::provider::{Lane, Provider};

        own_process!();
        let rt = crate::runtime::handle();
        let mem = MemoryProvider::default();
        mem.add_file("a.aac", &[0xffu8; 1000], 0);
        let path = lautta_core::vpath::VPath::parse(b"a.aac").unwrap();
        let reader = rt.block_on(async {
            let h = mem.open_read(&path, Lane::Interactive).await.unwrap();
            ReadAhead::new(Arc::from(h)).unwrap()
        });
        let ctx = reader_ptr(Arc::new(reader));
        app();
        let got = cpp!(unsafe [ctx as "void*"] -> QString as "QString" {
            struct FakeControl : QMediaPlayerControl {
                QMediaPlayer::State state() const override { return QMediaPlayer::StoppedState; }
                QMediaPlayer::MediaStatus mediaStatus() const override { return QMediaPlayer::LoadingMedia; }
                qint64 duration() const override { return 0; }
                qint64 position() const override { return 0; }
                void setPosition(qint64) override {}
                int volume() const override { return 100; }
                void setVolume(int) override {}
                bool isMuted() const override { return false; }
                void setMuted(bool) override {}
                int bufferStatus() const override { return 0; }
                bool isAudioAvailable() const override { return false; }
                bool isVideoAvailable() const override { return false; }
                bool isSeekable() const override { return false; }
                QMediaTimeRange availablePlaybackRanges() const override { return QMediaTimeRange(); }
                qreal playbackRate() const override { return 1; }
                void setPlaybackRate(qreal) override {}
                QMediaContent media() const override { return QMediaContent(); }
                const QIODevice *mediaStream() const override { return nullptr; }
                void setMedia(const QMediaContent &, QIODevice *) override {}
                void play() override {}
                void pause() override {}
                void stop() override {}
            };
            FakeControl control;
            LauttaMedia *m = lauttaMediaNew();
            m->player->follow(&control);
            QStringList steps;
            steps << QString::number(m->player->failure());
            emit control.error(QMediaPlayer::ResourceError, QStringLiteral("other"));
            steps << QString::number(m->player->failure());
            emit control.error(QMediaPlayer::MediaIsPlaylist, QStringLiteral("Media is loaded as a playlist"));
            steps << QString::number(m->player->failure());
            QCoreApplication::processEvents();
            steps << QString::number(m->player->failure());
            lauttaMediaStream(m, ctx, 1000);
            steps << QString::number(m->player->failure());
            lauttaMediaFree(m);
            return steps.join(QLatin1Char(' '));
        });
        assert_eq!(
            got.to_string(),
            "5 5 6 6 5",
            "the player's own error (no backend here), other control errors stay the player's, playlist guess, kept, a new stream starts clean"
        );
    }

    #[test]
    fn a_source_reads_the_playlist_guess_as_its_player_error() {
        own_process!();
        app();
        let m = cpp!(unsafe [] -> *mut c_void as "LauttaMedia*" {
            LauttaMedia *m = lauttaMediaNew();
            m->player->controlFailed(QMediaPlayer::MediaIsPlaylist);
            return m;
        });
        let mut source = MediaSource::default();
        source.media = m as usize;
        assert_eq!(source.player_info(3), 6);
        assert_eq!(error_kind(source.player_info(3).to_i32(), 2), "NotPlayable");
    }

    #[test]
    fn a_read_the_stream_could_not_answer_stops_the_player_and_says_why() {
        struct Lost;

        #[async_trait::async_trait]
        impl ReadHandle for Lost {
            fn size(&self) -> Option<u64> {
                Some(10_000)
            }
            async fn read_at(&self, _: u64, _: usize) -> Result<Vec<u8>> {
                Err(Error::new(ErrorKind::ConnectionLost, "handle closed"))
            }
        }

        own_process!();
        let reader = ReadAhead::new(Arc::new(Lost)).unwrap();
        let ctx = reader_ptr(Arc::new(reader));
        app();
        let m = cpp!(unsafe [ctx as "void*"] -> *mut c_void as "LauttaMedia*" {
            LauttaMedia *m = lauttaMediaNew();
            lauttaMediaStream(m, ctx, 10000);
            return m;
        });
        let mut source = MediaSource::default();
        source.media = m as usize;
        source.opened = true;
        source.want_play = true;
        source.poll();
        assert_eq!(source.errorKind.to_string(), "NotPlayable", "no backend here");
        let device = cpp!(unsafe [m as "LauttaMedia*"] -> *mut c_void as "LauttaMediaDevice*" {
            return m->device;
        });
        count_ready(device);
        assert_eq!(read_at(device, 0, 100).0, 0, "the file is asked, nothing yet");
        assert!(wait_ready(device, 1), "the device says when the answer is in");
        assert_eq!(read_at(device, 0, 100).0, -1, "the read failed");
        source.opened = false;
        source.poll();
        assert_eq!(
            source.errorKind.to_string(),
            "NotPlayable",
            "a new file not yet opened keeps the old stream's failure out"
        );
        source.opened = true;
        source.poll();
        assert_eq!(source.errorKind.to_string(), "ConnectionLost");
        assert_eq!(source.errorMessage.to_string(), "handle closed");
        assert!(!source.want_play, "the player is stopped");
        assert!(!source.read_failed(&Error::new(ErrorKind::ConnectionLost, "again")));
    }

    #[test]
    fn states_have_names() {
        own_process!();
        assert_eq!(state_name(0), "stopped");
        assert_eq!(state_name(1), "playing");
        assert_eq!(state_name(2), "paused");
        assert_eq!(state_name(7), "stopped");
    }

    #[test]
    fn the_device_reads_through_the_reader() {
        use lautta_core::provider::memory::MemoryProvider;

        use lautta_core::provider::{Lane, Provider};

        own_process!();
        let rt = crate::runtime::handle();
        let mem = MemoryProvider::default();
        mem.add_file("a.bin", &(0..=255u8).cycle().take(10_000).collect::<Vec<_>>(), 0);
        let path = lautta_core::vpath::VPath::parse(b"a.bin").unwrap();
        let reader = rt.block_on(async {
            let h = mem.open_read(&path, Lane::Interactive).await.unwrap();
            ReadAhead::new(Arc::from(h)).unwrap()
        });
        let ctx = reader_ptr(Arc::new(reader));
        let mut buf = [0u8; 1];
        assert_eq!(read_into(ctx, std::ptr::null_mut(), -1, buf.as_mut_ptr(), 1), -1);
        let device = new_device(ctx, 10_000);
        assert_eq!(read_at(device, 250, 100).0, 0, "not read yet");
        assert!(wait_ready(device, 1));
        let (got, data) = read_at(device, 250, 100);
        assert_eq!(got, 100);
        assert_eq!((data[0], data[10]), (250, 4));
        assert_eq!(read_at(device, 9_990, 100).0, 10, "cut at the end");
        free_device(device);
    }

    struct Paced {
        size: u64,
        end: u64,
        asked: Mutex<Vec<u64>>,
        called: std::sync::Condvar,
        gate: tokio::sync::Semaphore,
        answered: std::sync::atomic::AtomicBool,
    }

    impl Paced {
        fn new(size: u64, end: u64) -> Arc<Self> {
            Self::gated(size, end, tokio::sync::Semaphore::MAX_PERMITS)
        }

        fn gated(size: u64, end: u64, permits: usize) -> Arc<Self> {
            Arc::new(Self {
                size,
                end,
                asked: Mutex::default(),
                called: std::sync::Condvar::default(),
                gate: tokio::sync::Semaphore::new(permits),
                answered: std::sync::atomic::AtomicBool::default(),
            })
        }

        #[allow(clippy::significant_drop_tightening)]
        fn wait_asked(&self, what: impl Fn(&[u64]) -> bool) -> bool {
            let asked = self.asked.lock().unwrap();
            let (asked, _) = self
                .called
                .wait_timeout_while(asked, Duration::from_secs(10), |a| !what(a))
                .unwrap();
            what(&asked)
        }
    }

    #[async_trait::async_trait]
    impl ReadHandle for Paced {
        fn size(&self) -> Option<u64> {
            Some(self.size)
        }
        async fn read_at(&self, offset: u64, max: usize) -> Result<Vec<u8>> {
            self.asked.lock().unwrap().push(offset);
            self.called.notify_all();
            if let Ok(Ok(permit)) = tokio::time::timeout(Duration::from_secs(10), self.gate.acquire()).await {
                permit.forget();
            }
            self.answered.store(true, Ordering::Relaxed);
            Ok((offset..self.end).take(max).map(|i| (i % 251) as u8).collect())
        }
    }

    #[test]
    fn a_part_dropped_from_the_cache_is_asked_for_again() {
        own_process!();
        let file = Paced::new(12 << 20, 12 << 20);
        let ctx = reader_ptr(Arc::new(ReadAhead::new(Arc::<Paced>::clone(&file)).unwrap()));
        let device = new_device(ctx, 12 << 20);
        assert_eq!(read_at(device, 0, 100).0, 0);
        assert!(wait_ready(device, 1));
        assert_eq!(read_at(device, 0, 100).0, 100);
        let piece = |k: u64| (256 << 10) + k * (512 << 10);
        assert!(file.wait_asked(|a| a.contains(&piece(4))));
        assert_eq!(read_at(device, 2 << 20, 100).0, 100, "fetched ahead");
        assert!(file.wait_asked(|a| a.contains(&piece(8))));
        assert_eq!(read_at(device, 4 << 20, 100).0, 100, "fetched ahead");
        assert!(file.wait_asked(|a| a.contains(&piece(12))));
        assert_eq!(read_at(device, 0, 100).0, 0, "dropped once 6 MiB were cached");
        assert!(wait_ready(device, 2), "asked again");
        assert_eq!(
            file.asked.lock().unwrap().iter().filter(|at| **at == 0).count(),
            2
        );
        let (got, data) = read_at(device, 0, 100);
        assert_eq!((got, data[99]), (100, 99));
        free_device(device);
    }

    fn pattern(from: u64, len: usize) -> Vec<u8> {
        (from..).take(len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn a_read_longer_than_the_cache_holds_is_answered_whole_the_second_time() {
        own_process!();
        let size = 16u64 << 20;
        let file = Paced::new(size, size);
        let ctx = reader_ptr(Arc::new(ReadAhead::new(Arc::<Paced>::clone(&file)).unwrap()));
        let device = new_device(ctx, size.to_i64());
        let index = 9usize << 20;
        assert_eq!(read_at(device, 40, index).0, 0);
        assert!(wait_ready(device, 1));
        let after = 40 + index as u64;
        assert!(
            file.wait_asked(|a| a.contains(&(after + (512 << 10)))),
            "the fetch goes on behind it"
        );
        let (got, data) = read_at(device, 40, index);
        assert_eq!(got, index.to_i64());
        assert!(data == pattern(40, index), "the bytes asked for");
        assert_eq!(
            file.asked.lock().unwrap().iter().filter(|at| **at == 40).count(),
            1,
            "read once"
        );
        free_device(device);
    }

    #[test]
    fn an_answer_is_kept_for_its_own_read_only_and_given_once() {
        own_process!();
        let file = Paced::new(1000, 1000);
        let read = MediaRead {
            reader: Arc::new(ReadAhead::new(file).unwrap()),
            asked: AtomicU64::new(NOT_ASKED),
            answer: Mutex::default(),
        };
        let keep = || {
            read.keep(Some(Answer {
                offset: 10,
                want: 100,
                data: vec![7; 100],
            }));
        };
        keep();
        assert_eq!(read.data(10, 100).map(|d| d.len()), Some(100));
        assert_eq!(read.data(10, 100), None, "given once");
        keep();
        assert_eq!(read.data(10, 101), None, "more than was asked for");
        keep();
        assert_eq!(read.data(11, 100), None, "another place");
        assert_eq!(read.data(10, 100), None, "dropped once the player went elsewhere");
    }

    #[test]
    fn a_read_over_an_early_end_gives_what_there_is() {
        own_process!();
        let file = Paced::new(1000, 500);
        let ctx = reader_ptr(Arc::new(ReadAhead::new(file).unwrap()));
        let device = new_device(ctx, 1000);
        assert_eq!(read_at(device, 400, 300).0, 0);
        assert!(wait_ready(device, 1));
        assert_eq!(read_at(device, 400, 300), (100, pattern(400, 100)));
        free_device(device);
    }

    #[test]
    fn a_player_waiting_for_one_long_read_is_given_up_only_once_the_answer_is_in() {
        own_process!();
        app();
        let file = Paced::gated(1000, 1000, 0);
        let mut source = MediaSource::default();
        source.ensure_player();
        source.attach(Arc::new(ReadAhead::new(Arc::<Paced>::clone(&file)).unwrap()));
        let m = source.player_ptr();
        let device = cpp!(unsafe [m as "LauttaMedia*"] -> *mut c_void as "LauttaMediaDevice*" {
            return m->device;
        });
        count_ready(device);
        assert_eq!(read_at(device, 0, 100).0, 0);
        for _ in 0..200 {
            source.apply_poll(&reading(1, 0, 0, 0, 0));
        }
        assert_eq!(source.errorKind.to_string(), "", "the file is still coming");
        file.gate.add_permits(tokio::sync::Semaphore::MAX_PERMITS);
        assert!(wait_ready(device, 1));
        for _ in 0..40 {
            source.apply_poll(&reading(1, 0, 0, 0, 0));
        }
        assert_eq!(source.errorKind.to_string(), "NotPlayable");
    }

    #[test]
    fn a_player_that_keeps_asking_for_other_parts_is_still_given_up() {
        own_process!();
        assert_eq!(stuck_polls(3, true, false), 4, "another read, or none");
        assert_eq!(stuck_polls(3, true, true), 3, "the same read as before");
        assert_eq!(stuck_polls(3, false, true), 0);
        assert_eq!(stuck_polls(3, false, false), 0);
    }

    #[test]
    fn a_read_across_two_cached_pieces_comes_back_whole() {
        own_process!();
        let file = Paced::new(12 << 20, 12 << 20);
        let ctx = reader_ptr(Arc::new(ReadAhead::new(Arc::<Paced>::clone(&file)).unwrap()));
        let device = new_device(ctx, 12 << 20);
        assert_eq!(read_at(device, 0, 100).0, 0);
        assert!(wait_ready(device, 1));
        assert!(file.wait_asked(|a| a.contains(&((256 << 10) + (512 << 10)))));
        let seam = (256 << 10) - 10;
        let (got, data) = read_at(device, seam, 100);
        assert_eq!(got, 100, "the player never gets a short read");
        assert_eq!(data[10], ((256u64 << 10) % 251) as u8);
        free_device(device);
    }

    #[test]
    fn a_file_that_ends_early_wakes_nobody_after_a_wait() {
        own_process!();
        let file = Paced::new(1000, 500);
        let ctx = reader_ptr(Arc::new(ReadAhead::new(Arc::<Paced>::clone(&file)).unwrap()));
        let device = new_device(ctx, 1000);
        assert_eq!(read_at(device, 600, 100).0, 0);
        assert!(file.wait_asked(|a| a == [600]));
        let end = std::time::Instant::now() + Duration::from_millis(300);
        while std::time::Instant::now() < end {
            wait_ready(device, 0);
        }
        let ready = cpp!(unsafe [device as "LauttaMediaDevice*"] -> i32 as "int" {
            return device->property("ready").toInt();
        });
        assert_eq!(ready, 0, "no data to wake the player for");
        free_device(device);
    }

    #[test]
    fn a_read_the_reader_has_not_got_yet_never_waits_for_the_file() {
        own_process!();
        let file = Paced::gated(1000, 1000, 0);
        let ctx = reader_ptr(Arc::new(ReadAhead::new(Arc::<Paced>::clone(&file)).unwrap()));
        let device = new_device(ctx, 1000);
        assert_eq!(read_at(device, 0, 100).0, 0);
        assert!(
            !file.answered.load(Ordering::Relaxed),
            "the read did not wait for the file"
        );
        file.gate.add_permits(1);
        assert!(wait_ready(device, 1));
        let (got, data) = read_at(device, 0, 100);
        assert_eq!((got, data[99]), (100, 99));
        free_device(device);
    }

    #[test]
    fn a_read_asked_again_before_the_answer_asks_the_file_once_after_a_wait() {
        own_process!();
        let file = Paced::gated(1000, 1000, 0);
        let ctx = reader_ptr(Arc::new(ReadAhead::new(Arc::<Paced>::clone(&file)).unwrap()));
        let device = new_device(ctx, 1000);
        assert_eq!(read_at(device, 0, 100).0, 0);
        assert_eq!(read_at(device, 0, 100).0, 0);
        assert!(file.wait_asked(|a| !a.is_empty()));
        let (asked, _) = file
            .called
            .wait_timeout_while(file.asked.lock().unwrap(), Duration::from_millis(300), |a| {
                a.len() < 2
            })
            .unwrap();
        assert_eq!(*asked, [0]);
        drop(asked);
        file.gate.add_permits(tokio::sync::Semaphore::MAX_PERMITS - 1);
        assert!(wait_ready(device, 1));
        free_device(device);
    }

    #[test]
    fn a_held_device_reads_nothing_until_a_seek_or_the_release() {
        use lautta_core::provider::memory::MemoryProvider;

        use lautta_core::provider::{Lane, Provider};

        own_process!();
        let rt = crate::runtime::handle();
        let mem = MemoryProvider::default();
        mem.add_file("a.bin", &(0..=255u8).cycle().take(100_000).collect::<Vec<_>>(), 0);
        let path = lautta_core::vpath::VPath::parse(b"a.bin").unwrap();
        let reader = rt.block_on(async {
            let h = mem.open_read(&path, Lane::Interactive).await.unwrap();
            let reader = ReadAhead::new(Arc::from(h)).unwrap();
            reader.read(0, 1).await.unwrap();
            reader
        });
        let ctx = reader_ptr(Arc::new(reader));
        app();
        let got = cpp!(unsafe [ctx as "void*"] -> QString as "QString" {
            LauttaMediaDevice device(ctx, 100000);
            QStringList steps;
            auto step = [&]() {
                QByteArray b = device.read(100);
                steps << QStringLiteral("%1@%2").arg(b.size()).arg(b.isEmpty() ? -1 : int(uchar(b.at(0))));
            };
            step();
            device.hold();
            step();
            device.releaseLater();
            step();
            QCoreApplication::sendPostedEvents(&device, 0);
            step();
            device.hold();
            device.seek(300);
            step();
            return steps.join(QLatin1Char(' '));
        });
        assert_eq!(
            got.to_string(),
            "100@0 0@-1 0@-1 100@100 100@44",
            "read, held, held until the release is handled, released, seek releases"
        );
    }

    fn lost_reader() -> Arc<ReadAhead> {
        use lautta_core::provider::memory::MemoryProvider;
        use lautta_core::provider::{Lane, Provider};
        let mem = MemoryProvider::default();
        mem.add_file("a.aac", &[0xffu8; 1000], 0);
        let path = lautta_core::vpath::VPath::parse(b"a.aac").unwrap();
        crate::runtime::handle().block_on(async {
            let h = mem.open_read(&path, Lane::Interactive).await.unwrap();
            Arc::new(ReadAhead::new(Arc::from(h)).unwrap())
        })
    }

    #[test]
    fn a_ten_bit_film_plays_only_without_a_hardware_decoder() {
        use lautta_core::provider::memory::MemoryProvider;

        use lautta_core::provider::{Lane, Provider};

        own_process!();
        let boxed = |kind: &[u8], fields: usize, body: &[u8]| {
            let size = u32::try_from(8 + fields + body.len()).unwrap();
            [&size.to_be_bytes(), kind, &vec![0; fields], body].concat()
        };
        let movie = |profile: u8| {
            let video = boxed(b"avc1", 78, &boxed(b"avcC", 0, &[1, profile, 0, 30]));
            boxed(b"moov", 0, &boxed(b"stsd", 8, &video))
        };
        let mem = MemoryProvider::default();
        mem.add_file("8.mp4", &movie(100), 0);
        mem.add_file("10.mp4", &movie(110), 0);
        let dir = tempfile::tempdir().unwrap();
        let (there, gone) = (dir.path().to_path_buf(), dir.path().join("gone"));
        let refused = |name: &str, decoder: &Path| {
            let path = lautta_core::vpath::VPath::parse(name.as_bytes()).unwrap();
            crate::runtime::handle().block_on(async {
                let file = mem.open_read(&path, Lane::Interactive).await.unwrap();
                playable(Arc::from(file), decoder).await.unwrap().err()
            })
        };
        let beyond = "H.264 with more than 8 bit per colour is beyond this device's decoder";
        assert_eq!(refused("10.mp4", &there), Some(beyond));
        assert_eq!(refused("10.mp4", &gone), None);
        assert_eq!(refused("8.mp4", &there), None);
    }

    #[test]
    fn a_film_given_up_stays_with_the_player_only_where_the_decoder_may_hold_on() {
        own_process!();
        let kept = |decoder_may_hold_on: bool| {
            app();
            cpp!(unsafe [decoder_may_hold_on as "bool"] -> bool as "bool" {
                QMediaPlayer player;
                player.setMedia(QUrl(QStringLiteral("file:///film.mkv")));
                lauttaTakeFilmAway(&player, decoder_may_hold_on);
                return !player.media().isNull();
            })
        };
        assert!(kept(true));
        assert!(!kept(false));
    }

    #[test]
    fn a_released_reader_is_freed() {
        own_process!();
        let reader = lost_reader();
        let ctx = reader_ptr(Arc::clone(&reader));
        assert_eq!(Arc::strong_count(&reader), 2);
        release_reader(ctx);
        assert_eq!(Arc::strong_count(&reader), 1);
    }

    fn repeated(stops_after: i32, times: i32) -> String {
        app();
        cpp!(unsafe [stops_after as "int", times as "int"] -> QString as "QString" {
            QObject owner;
            int asked = 0;
            int gaveUp = 0;
            QPointer<QTimer> repeat = lauttaRepeat(&owner, times, [&asked, stops_after]() {
                return ++asked <= stops_after;
            }, [&gaveUp]() { ++gaveUp; });
            QEventLoop loop;
            QObject::connect(repeat.data(), &QObject::destroyed, &loop, &QEventLoop::quit);
            QTimer::singleShot(20000, &loop, &QEventLoop::quit);
            loop.exec();
            return QStringLiteral("asked %1, gave up %2, %3")
                .arg(asked).arg(gaveUp).arg(repeat ? QStringLiteral("goes on") : QStringLiteral("over"));
        })
        .to_string()
    }

    #[test]
    fn a_film_that_still_loads_after_its_end_was_told_often_enough_is_given_up_once() {
        own_process!();
        assert_eq!(repeated(i32::MAX, 3), "asked 3, gave up 1, over");
        assert_eq!(repeated(2, 3), "asked 3, gave up 0, over", "the last one helped");
        assert_eq!(
            repeated(0, 3),
            "asked 1, gave up 0, over",
            "nothing loads any more"
        );
    }

    #[test]
    fn a_closed_source_frees_its_player() {
        own_process!();
        app();
        let mut source = MediaSource::default();
        source.ensure_player();
        let m = source.player_ptr();
        let watch = cpp!(unsafe [m as "LauttaMedia*"] -> *mut c_void as "QPointer<QObject>*" {
            return new QPointer<QObject>(m->player);
        });
        drop(source);
        let gone = cpp!(unsafe [watch as "QPointer<QObject>*"] -> bool as "bool" {
            bool gone = watch->isNull();
            delete watch;
            return gone;
        });
        assert!(gone);
    }

    cpp! {{
        #include <QtCore/QEventLoop>
        #include <QtQml/QQmlComponent>
        #include <QtQml/QQmlContext>
    }}

    fn listen_for_changes(source: *mut c_void) -> *mut c_void {
        app();
        cpp!(unsafe [source as "QObject *"] -> *mut c_void as "QObject *" {
            static QQmlEngine *engine = new QQmlEngine;
            QQmlComponent component(engine);
            component.setData("import QtQml 2.2\n"
                              "QtObject {\n"
                              "    property QtObject source\n"
                              "    property int heard: 0\n"
                              "    Component.onCompleted: source.changed.connect(function () { heard += 1 })\n"
                              "}\n", QUrl());
            QObject *listener = component.beginCreate(engine->rootContext());
            listener->setProperty("source", QVariant::fromValue(source));
            component.completeCreate();
            return listener;
        })
    }

    fn heard(listener: *mut c_void) -> i32 {
        cpp!(unsafe [listener as "QObject *"] -> i32 as "int" {
            return listener->property("heard").toInt();
        })
    }

    fn reading(state: i32, position: i64, duration: i64, code: i32, status: i32) -> PlayerReading {
        PlayerReading {
            state,
            position,
            duration,
            code,
            status,
        }
    }

    fn quiet() -> PlayerReading {
        reading(0, 0, 0, 0, 0)
    }

    fn count_player_errors(source: &MediaSource) {
        let m = source.player_ptr();
        cpp!(unsafe [m as "LauttaMedia*"] {
            QObject::connect(m->player, static_cast<void (QMediaPlayer::*)(QMediaPlayer::Error)>(&QMediaPlayer::error), m->player, [m]() {
                m->player->setProperty("errors", m->player->property("errors").toInt() + 1);
            });
        });
    }

    fn player_errors(source: &MediaSource) -> i32 {
        let m = source.player_ptr();
        cpp!(unsafe [m as "LauttaMedia*"] -> i32 as "int" {
            QCoreApplication::processEvents(QEventLoop::AllEvents, 10);
            return m->player->property("errors").toInt();
        })
    }

    #[test]
    fn a_poll_tells_qml_only_when_something_it_shows_changed() {
        own_process!();
        app();
        let boxed = QObjectBox::new(MediaSource::default());
        let source = boxed.pinned();
        let listener = listen_for_changes(source.get_or_create_cpp_object());
        source.borrow_mut().ensure_player();
        let poll = |r: PlayerReading| {
            source.borrow_mut().apply_poll(&r);
            heard(listener)
        };
        assert_eq!(poll(quiet()), 1, "the first state is news");
        assert_eq!(poll(quiet()), 1, "the same again is not");
        assert_eq!(poll(reading(0, 500, 0, 0, 0)), 2, "a new position");
        assert_eq!(poll(reading(0, 500, 9000, 0, 0)), 3, "a new length");
        assert_eq!(poll(reading(2, 500, 9000, 0, 0)), 4, "a new state alone");
        assert_eq!(
            poll(reading(0, 600, 9000, 0, 0)),
            5,
            "a new state with a new position"
        );
        let s = source.borrow();
        assert_eq!(
            (s.position, s.duration, s.state.to_string()),
            (600.0, 9000.0, "stopped".to_owned())
        );
    }

    #[test]
    fn a_failing_player_says_so_once_even_while_it_moves() {
        own_process!();
        app();
        let boxed = QObjectBox::new(MediaSource::default());
        let source = boxed.pinned();
        let listener = listen_for_changes(source.get_or_create_cpp_object());
        source.borrow_mut().ensure_player();
        source.borrow_mut().opened = true;
        source.borrow_mut().local = true;
        let poll = |r: PlayerReading| {
            source.borrow_mut().apply_poll(&r);
            heard(listener)
        };
        assert_eq!(poll(quiet()), 1);
        assert_eq!(poll(reading(0, 0, 0, 3, 0)), 2, "a failure alone is news");
        assert_eq!(source.borrow().errorKind.to_string(), "ConnectionLost");
        assert_eq!(
            poll(reading(0, 0, 0, 4, 0)),
            3,
            "another failure with nothing else new"
        );
        assert_eq!(
            poll(reading(0, 100, 0, 3, 0)),
            4,
            "a failure while the position moves"
        );
        assert_eq!(source.borrow().errorKind.to_string(), "ConnectionLost");
    }

    #[test]
    fn a_server_stream_the_player_refuses_is_said_at_once() {
        own_process!();
        app();
        for code in [1, 2] {
            let mut source = MediaSource::default();
            source.ensure_player();
            source.opened = true;
            source.apply_poll(&reading(0, 0, 0, code, 0));
            assert_eq!(source.errorKind.to_string(), "NotPlayable", "code {code}");
        }
    }

    #[test]
    fn a_player_that_never_starts_is_given_up_on_the_fortieth_stuck_poll() {
        own_process!();
        app();
        let boxed = QObjectBox::new(MediaSource::default());
        let source = boxed.pinned();
        let listener = listen_for_changes(source.get_or_create_cpp_object());
        source.borrow_mut().ensure_player();
        source.borrow_mut().opened = true;
        source.borrow_mut().want_play = true;
        let stuck = || reading(1, 0, 0, 0, 0);
        source.borrow_mut().apply_poll(&stuck());
        let first = heard(listener);
        for _ in 1..39 {
            source.borrow_mut().apply_poll(&stuck());
        }
        assert_eq!(
            source.borrow().errorKind.to_string(),
            "",
            "39 stuck polls are not enough"
        );
        assert_eq!(heard(listener), first);
        source.borrow_mut().apply_poll(&reading(1, 0, -1, 0, 0));
        assert_eq!(source.borrow().errorKind.to_string(), "NotPlayable");
        assert!(!source.borrow().want_play, "the player is stopped");
        assert_eq!(
            heard(listener),
            first + 1,
            "the give-up with a new length is news"
        );
        let lone = QObjectBox::new(MediaSource::default());
        let alone = lone.pinned();
        let alone_heard = listen_for_changes(alone.get_or_create_cpp_object());
        alone.borrow_mut().ensure_player();
        alone.borrow_mut().opened = true;
        for _ in 0..40 {
            alone.borrow_mut().apply_poll(&stuck());
        }
        assert_eq!(alone.borrow().errorKind.to_string(), "NotPlayable");
        assert_eq!(heard(alone_heard), 2, "the first state, then the give-up alone");
    }

    #[test]
    fn a_file_not_yet_opened_is_never_given_up_on() {
        own_process!();
        app();
        let mut source = MediaSource::default();
        source.ensure_player();
        for _ in 0..50 {
            source.apply_poll(&reading(1, 0, 0, 0, 0));
        }
        assert_eq!(source.errorKind.to_string(), "");
    }

    #[test]
    fn the_player_is_polled_while_it_loads_seeks_or_waits_to_play() {
        own_process!();
        app();
        let fresh = || {
            let mut s = MediaSource::default();
            s.state = qstr("stopped");
            s
        };
        let mut idle = fresh();
        idle.loading = true;
        assert!(!idle.should_poll(), "no player, no polls");
        idle.ensure_player();
        idle.loading = false;
        assert!(!idle.should_poll(), "nothing going on");
        let mut s = fresh();
        s.ensure_player();
        s.loading = true;
        assert!(s.should_poll(), "loading");
        let mut s = fresh();
        s.ensure_player();
        s.seek_once_playing = Some(10);
        assert!(
            !s.should_poll(),
            "a waiting seek is looked at once playback starts"
        );
        let mut s = fresh();
        s.ensure_player();
        s.want_play = true;
        assert!(s.should_poll(), "waits to play a file still opening");
        s.errorKind = qstr("NotPlayable");
        assert!(!s.should_poll(), "a failed file waits for nothing");
        s.errorKind = QString::default();
        s.opened = true;
        assert!(!s.should_poll(), "an open file that is stopped waits for nothing");
        s.want_play = false;
        s.opened = false;
        assert!(!s.should_poll(), "a file nobody wants to play waits for nothing");
    }

    #[test]
    fn a_player_the_system_resumed_is_shown_as_it_is_without_a_tap() {
        own_process!();
        app();
        let boxed = QObjectBox::new(MediaSource::default());
        let source = boxed.pinned();
        listen_for_changes(source.get_or_create_cpp_object());
        source.borrow_mut().ensure_player();
        source.borrow_mut().state = qstr("paused");
        assert!(!source.borrow().polling, "a paused player is not watched");
        let m = source.borrow().player_ptr();
        cpp!(unsafe [m as "LauttaMedia*"] { emit m->player->stateChanged(QMediaPlayer::PlayingState); });
        crate::wait::eventually_blocking("the player's own state", || {
            cpp!(unsafe [] { QCoreApplication::processEvents(); });
            source.borrow().state.to_string() == "stopped"
        });
        crate::wait::eventually_blocking("the polls to end", || {
            cpp!(unsafe [] { QCoreApplication::processEvents(); });
            !source.borrow().polling
        });
    }

    #[test]
    fn a_wake_without_a_player_starts_no_polls() {
        own_process!();
        app();
        let mut source = MediaSource::default();
        source.wake();
        assert!(!source.polling);
        source.ensure_player();
        source.wake();
        assert!(source.polling);
    }

    #[test]
    fn play_asks_the_player_only_once_the_file_is_open() {
        own_process!();
        app();
        let mut waiting = MediaSource::default();
        waiting.ensure_player();
        count_player_errors(&waiting);
        waiting.play();
        assert!(waiting.want_play);
        assert_eq!(player_errors(&waiting), 0, "the player was not asked");
        let mut open = MediaSource::default();
        open.ensure_player();
        count_player_errors(&open);
        open.opened = true;
        open.play();
        assert_eq!(
            player_errors(&open),
            1,
            "the player was asked and has no backend here"
        );
    }

    #[test]
    fn pause_means_nobody_wants_playback_any_more() {
        own_process!();
        app();
        let mut source = MediaSource::default();
        source.ensure_player();
        source.play();
        source.pause();
        assert!(!source.want_play);
    }

    #[test]
    fn a_seek_on_a_stream_holds_its_reads_until_the_player_moved() {
        own_process!();
        app();
        let mut source = MediaSource::default();
        source.ensure_player();
        source.attach(lost_reader());
        let m = source.player_ptr();
        let held = || cpp!(unsafe [m as "LauttaMedia*"] -> bool as "bool" { return m->device->held(); });
        assert!(!held());
        source.seek_player(500);
        assert!(held(), "reads wait for the seek");
    }

    struct Gone;

    #[async_trait::async_trait]
    impl ReadHandle for Gone {
        fn size(&self) -> Option<u64> {
            Some(10_000)
        }
        async fn read_at(&self, _: u64, _: usize) -> Result<Vec<u8>> {
            Err(Error::new(ErrorKind::ConnectionLost, "gone"))
        }
    }

    fn failed_stream(source: &mut MediaSource) {
        source.ensure_player();
        source.attach(Arc::new(ReadAhead::new(Arc::new(Gone)).unwrap()));
        let m = source.player_ptr();
        let device = cpp!(unsafe [m as "LauttaMedia*"] -> *mut c_void as "LauttaMediaDevice*" {
            return m->device;
        });
        count_ready(device);
        assert_eq!(read_at(device, 0, 100).0, 0);
        assert!(wait_ready(device, 1));
        assert!(source.read_failure().is_some(), "the stream has failed");
    }

    const FILM: &str = "lautta://nv-qt-media/film.mp4";

    fn nas_with_a_film() -> (tempfile::TempDir, lautta_core::provider::memory::MemoryProvider) {
        use lautta_core::locations::{Location, LocationKind};
        app();
        let home = tempfile::tempdir().unwrap();
        let core = crate::runtime::init(lautta_core::paths::AppPaths::new(home.path())).unwrap();
        let nas = lautta_core::provider::memory::MemoryProvider::default();
        nas.add_file("film.mp4", &[0u8; 1000], 1);
        let kind = LocationKind::Server {
            provider: "sftp".into(),
        };
        core.locations.register(
            Location::remote("nv-qt-media", kind, "NAS", None),
            Arc::new(nas.clone()),
        );
        (home, nas)
    }

    fn eventually(what: &str, cond: impl Fn() -> bool) {
        crate::wait::eventually_blocking(what, || {
            cpp!(unsafe [] { QCoreApplication::processEvents(); });
            cond()
        });
    }

    #[test]
    fn play_after_the_server_was_gone_goes_on_where_it_stopped() {
        own_process!();
        let (_home, nas) = nas_with_a_film();
        let boxed = QObjectBox::new(MediaSource::default());
        let source = boxed.pinned();
        source.get_or_create_cpp_object();
        source.borrow_mut().uri = qstr(FILM);
        failed_stream(&mut source.borrow_mut());
        source.borrow_mut().apply_poll(&reading(1, 61_000, 90_000, 0, 0));
        source.borrow_mut().apply_poll(&reading(0, 0, 90_000, 0, 0));
        assert_eq!(source.borrow().errorKind.to_string(), "ConnectionLost");
        assert!(source.borrow().getCanRetry());
        assert_eq!(source.borrow().position, 61_000.0, "the place stays");

        nas.fail_next(
            "open_read",
            "film.mp4",
            Error::kind(ErrorKind::NetworkUnreachable),
        );
        source.borrow_mut().play();
        assert_eq!(source.borrow().errorKind.to_string(), "", "the error goes away");
        assert!(source.borrow().loading, "the file is opened again");
        eventually("the server still gone", || !source.borrow().loading);
        assert_eq!(source.borrow().errorKind.to_string(), "NetworkUnreachable");
        assert_eq!(source.borrow().position, 61_000.0, "the place stays");

        source.borrow_mut().play();
        eventually("the file open", || source.borrow().opened);
        assert!(source.borrow().read_failure().is_none(), "a new stream");
        assert!(source.borrow().want_play);
        source.borrow_mut().apply_poll(&reading(1, 0, 90_000, 0, 0));
        assert_eq!(source.borrow().position, 61_000.0, "the place stays");
        source.borrow_mut().apply_poll(&reading(1, 200, 90_000, 0, 0));
        assert_eq!(source.borrow().seek_once_playing, None);
        let m = source.borrow().player_ptr();
        assert!(
            cpp!(unsafe [m as "LauttaMedia*"] -> bool as "bool" { return m->device->held(); }),
            "the player was sent to the place"
        );
    }

    fn player_page() -> *mut c_void {
        crate::register_types();
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../qml/components/viewers/MediaPlayback.qml"
        );
        let file = QString::from(file);
        cpp!(unsafe [file as "QString"] -> *mut c_void as "QObject *" {
            QQmlComponent component(new QQmlEngine, QUrl::fromLocalFile(file));
            QObject *page = component.create();
            if (!page)
                qWarning("%s", qPrintable(component.errorString()));
            return page;
        })
    }

    fn set(page: *mut c_void, name: &str, value: impl Into<QVariant>) {
        let (name, value): (QString, QVariant) = (name.into(), value.into());
        cpp!(unsafe [page as "QObject *", name as "QString", value as "QVariant"] {
            page->setProperty(name.toLatin1().constData(), value);
        });
    }

    fn shows(page: *mut c_void, name: &str) -> String {
        let name = QString::from(name);
        cpp!(unsafe [page as "QObject *", name as "QString"] -> QString as "QString" {
            return page->property(name.toLatin1().constData()).toString();
        })
        .to_string()
    }

    #[test]
    fn a_page_offers_play_again_only_when_the_server_was_out_of_reach() {
        own_process!();
        let (_home, nas) = nas_with_a_film();
        nas.fail_next(
            "open_read",
            "film.mp4",
            Error::kind(ErrorKind::NetworkUnreachable),
        );
        let page = player_page();
        assert!(!page.is_null());
        set(page, "uri", qstr(FILM));
        eventually("the server out of reach", || !shows(page, "errorKind").is_empty());
        assert_eq!(shows(page, "errorKind"), "NetworkUnreachable");
        assert_eq!(
            (shows(page, "canRetry"), shows(page, "failed")),
            ("true".into(), "false".into())
        );
        cpp!(unsafe [page as "QObject *"] { QMetaObject::invokeMethod(page, "toggle"); });
        assert_eq!(
            (shows(page, "errorKind"), shows(page, "loading")),
            (String::new(), "true".into())
        );

        set(page, "uri", qstr("lautta://nv-qt-media/none.mp4"));
        eventually("the missing file", || shows(page, "errorKind") == "NotFound");
        assert_eq!(
            (shows(page, "canRetry"), shows(page, "failed")),
            ("false".into(), "true".into())
        );
    }

    #[test]
    fn play_on_a_stream_that_broke_while_paused_opens_it_again_at_once() {
        own_process!();
        let (_home, _nas) = nas_with_a_film();
        let boxed = QObjectBox::new(MediaSource::default());
        let source = boxed.pinned();
        source.borrow_mut().uri = qstr(FILM);
        failed_stream(&mut source.borrow_mut());
        source.borrow_mut().position = 5_000.0;
        source.borrow_mut().play();
        assert!(source.borrow().loading && source.borrow().want_play);
        assert_eq!(source.borrow().errorKind.to_string(), "");
        assert_eq!(source.borrow().seek_once_playing, Some(5_000));
    }

    #[test]
    fn a_place_picked_while_the_server_is_away_is_kept_for_when_it_is_back() {
        own_process!();
        let (_home, _nas) = nas_with_a_film();
        let boxed = QObjectBox::new(MediaSource::default());
        let source = boxed.pinned();
        source.borrow_mut().uri = qstr(FILM);
        failed_stream(&mut source.borrow_mut());
        source.borrow_mut().apply_poll(&reading(0, 0, 90_000, 0, 0));
        assert!(source.borrow().getCanRetry());
        assert_eq!(source.borrow().seek_once_playing, None, "it failed at the start");
        source.borrow_mut().seek(30_000.0);
        assert_eq!(source.borrow().position, 30_000.0);
        source.borrow_mut().play();
        assert_eq!(source.borrow().seek_once_playing, Some(30_000));
    }

    fn has_stream(source: &MediaSource) -> bool {
        let m = source.player_ptr();
        cpp!(unsafe [m as "LauttaMedia*"] -> bool as "bool" { return m->device != nullptr; })
    }

    #[test]
    fn a_stopped_player_has_no_stream_left_to_wait_for() {
        own_process!();
        app();
        let mut source = MediaSource::default();
        source.ensure_player();
        let reader = lost_reader();
        source.attach(Arc::clone(&reader));
        assert_eq!((has_stream(&source), Arc::strong_count(&reader)), (true, 2));
        source.stop();
        assert_eq!((has_stream(&source), Arc::strong_count(&reader)), (false, 1));
        source.attach(Arc::clone(&reader));
        assert_eq!((has_stream(&source), Arc::strong_count(&reader)), (true, 2));
        source.attach(lost_reader());
        assert_eq!(Arc::strong_count(&reader), 1, "a new stream ends the old one");
    }

    #[test]
    fn what_the_player_says_after_it_was_stopped_is_not_shown_as_an_error() {
        own_process!();
        app();
        let mut source = MediaSource::default();
        failed_stream(&mut source);
        source.apply_poll(&reading(1, 61_000, 90_000, 0, 0));
        assert_eq!(source.errorKind.to_string(), "ConnectionLost");
        source.apply_poll(&reading(0, 0, 90_000, 1, 8));
        assert_eq!(source.errorKind.to_string(), "ConnectionLost");
        assert!(source.getCanRetry(), "Play can still go on");
    }

    #[test]
    fn play_is_still_wanted_while_the_stopped_player_says_the_film_ended() {
        own_process!();
        let mut source = MediaSource::default();
        source.want_play = true;
        source.apply_poll(&reading(0, 0, 90_000, 0, END_OF_MEDIA));
        assert!(source.want_play, "the file is being opened again");
        source.opened = true;
        source.apply_poll(&reading(0, 0, 90_000, 0, END_OF_MEDIA));
        assert!(!source.want_play, "the film itself ended");
    }

    #[test]
    fn play_does_not_open_a_file_again_that_failed_for_another_reason() {
        own_process!();
        let (_home, _nas) = nas_with_a_film();
        for kind in ["", "NotPlayable", "PartlyPlayable", "NotFound"] {
            let mut source = MediaSource::default();
            source.ensure_player();
            source.uri = qstr(FILM);
            source.errorKind = qstr(kind);
            source.play();
            assert!(!source.loading, "{kind}");
            assert_eq!(source.errorKind.to_string(), kind);
        }
    }

    #[test]
    fn a_stream_that_breaks_at_the_very_start_has_no_place_to_go_back_to() {
        own_process!();
        app();
        let mut source = MediaSource::default();
        failed_stream(&mut source);
        source.apply_poll(&reading(1, 0, 90_000, 0, 0));
        assert_eq!(source.errorKind.to_string(), "ConnectionLost");
        assert_eq!(source.seek_once_playing, None);
    }

    #[test]
    fn a_suspended_film_goes_on_later_only_if_it_played() {
        own_process!();
        app();
        for (want_play, kind, goes_on) in [
            (true, "", true),
            (true, "PartlyPlayable", true),
            (true, "NotPlayable", false),
            (true, "ConnectionLost", false),
            (false, "", false),
        ] {
            let mut source = MediaSource::default();
            source.ensure_player();
            source.want_play = want_play;
            source.errorKind = qstr(kind);
            source.setSuspended(true);
            assert!(source.suspended);
            assert_eq!(
                source.want_play,
                want_play && !goes_on,
                "{want_play} {kind}: paused"
            );
            source.want_play = false;
            source.setSuspended(false);
            assert!(!source.suspended);
            assert_eq!(source.want_play, goes_on, "{want_play} {kind}");
        }
    }

    #[test]
    fn a_film_suspended_twice_goes_on_and_one_paused_in_between_does_not() {
        own_process!();
        app();
        let mut source = MediaSource::default();
        source.ensure_player();
        source.want_play = true;
        source.setSuspended(true);
        source.setSuspended(true);
        source.setSuspended(false);
        assert!(source.want_play, "the same news twice changes nothing");
        source.pause();
        source.setSuspended(true);
        source.setSuspended(false);
        assert!(!source.want_play);
    }

    #[test]
    fn a_film_that_ended_does_not_start_over() {
        own_process!();
        app();
        for (state, status, wanted) in [(0, 7, false), (1, 7, true), (2, 7, true), (0, 6, true)] {
            let mut source = MediaSource::default();
            source.ensure_player();
            source.opened = true;
            source.want_play = true;
            source.apply_poll(&reading(state, 500, 500, 0, status));
            assert_eq!(source.want_play, wanted, "state {state}, status {status}");
        }
    }

    #[test]
    fn only_a_page_with_a_picture_is_suspended_in_the_background() {
        own_process!();
        app();
        let page = player_page();
        assert!(!page.is_null());
        let suspended = || {
            cpp!(unsafe [page as "QObject *"] -> bool as "bool" {
                return page->property("videoSource").value<QObject *>()->property("suspended").toBool();
            })
        };
        set(page, "appActive", false);
        assert!(!suspended(), "sound plays on");
        cpp!(unsafe [page as "QObject *"] {
            page->setProperty("output", QVariant::fromValue(page));
        });
        assert!(suspended(), "a film does not");
        set(page, "appActive", true);
        assert!(!suspended(), "back in front");
    }

    #[test]
    fn a_later_seek_takes_the_place_of_a_waiting_one() {
        own_process!();
        app();
        let mut source = MediaSource::default();
        source.ensure_player();
        source.opened = true;
        source.state = qstr("playing");
        source.seek_once_playing = Some(61_000);
        source.seek(3_000.0);
        assert_eq!(source.seek_once_playing, Some(3_000));
        assert_eq!(source.position, 3_000.0);
    }

    #[test]
    fn a_stream_that_failed_to_read_is_news_alone_or_with_a_move() {
        own_process!();
        app();
        for moved in [false, true] {
            let boxed = QObjectBox::new(MediaSource::default());
            let source = boxed.pinned();
            let listener = listen_for_changes(source.get_or_create_cpp_object());
            failed_stream(&mut source.borrow_mut());
            source.borrow_mut().errorKind = QString::default();
            source.borrow_mut().state = qstr("stopped");
            let before = heard(listener);
            source
                .borrow_mut()
                .apply_poll(&reading(0, i64::from(moved) * 100, 0, 0, 0));
            assert_eq!(source.borrow().errorKind.to_string(), "ConnectionLost");
            assert_eq!(heard(listener), before + 1, "moved: {moved}");
        }
    }
}
