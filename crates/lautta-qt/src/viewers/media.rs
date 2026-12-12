// SPDX-License-Identifier: LGPL-2.1-or-later

use super::{parse_uri, qstr, run_then};
use crate::runtime::{core, spawn_then};
use cpp::cpp;
use lautta_core::app_viewers::ReadAhead;
use lautta_core::error::{Error, Result};
use lautta_core::org::recents::RecentKind;
use lautta_core::preview::boxes::nested_too_deeply;
use lautta_core::provider::local::read_file;
use lautta_core::provider::{ProgressSink, ReadHandle};
use qmetaobject::prelude::*;
use qmetaobject::{qml_register_type, QPointer};
use std::mem::ManuallyDrop;
use std::os::raw::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub fn register() {
    qml_register_type::<MediaSource>(&crate::qml_uri(), 1, 0, &crate::cstr("MediaSource"));
}

const POLL: Duration = Duration::from_millis(250);
const START_LIMIT: Duration = Duration::from_secs(10);
const ANSWER_LIMIT: Duration = Duration::from_secs(4);
const POLLS_AFTER_WAKE: u32 = 4;

cpp! {{
    #include <QtMultimedia/QMediaPlayer>
    #include <QtMultimedia/QMediaContent>
    #include <QtMultimedia/QMediaPlayerControl>
    #include <QtMultimedia/QMediaService>
    #include <QtMultimedia/QMetaDataReaderControl>
    #include <QtMultimedia/QMediaAvailabilityControl>
    #include <QtCore/QCoreApplication>
    #include <QtCore/QEvent>
    #include <QtCore/QIODevice>
    #include <QtCore/QMutex>
    #include <QtCore/QPointer>
    #include <QtCore/QSemaphore>
    #include <QtCore/QThread>
    #include <QtCore/QTimer>
    #include <atomic>
    #include <functional>
    #include <memory>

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
    struct LauttaPlayerState {
        std::atomic<qint64> position{0};
        std::atomic<qint64> duration{0};
        std::atomic<int> state{0};
        std::atomic<int> failure{0};
        std::atomic<int> status{0};
        std::atomic<quint64> asked{0};
        std::atomic<quint64> answered{0};
        QMutex lock;
        QString error;
    };

    class LauttaPlayer : public QMediaPlayer {
    public:
        LauttaPlayer() : QMediaPlayer(nullptr, QMediaPlayer::StreamPlayback)
        {
            if (QMediaService *s = service())
                follow(s->requestControl<QMediaPlayerControl *>());
            failed = unplayable();
            connect(this, static_cast<void (QMediaPlayer::*)(QMediaPlayer::Error)>(&QMediaPlayer::error), this,
                    [this](QMediaPlayer::Error e) {
                        failed = e;
                        failText = errorString();
                    });
        }
        ~LauttaPlayer() override
        {
            setMedia(QMediaContent());
            delete device;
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
        int failure() const { return refused != NoError ? refused : failed; }
        int unplayable() const { return service() ? NoError : ServiceMissingError; }

        void start()
        {
            failed = NoError;
            failText.clear();
            play();
        }

        void dropDevice()
        {
            if (!device)
                return;
            stop();
            setMedia(QMediaContent());
            delete device;
            device = nullptr;
        }

        void stream(void *ctx, qint64 size)
        {
            dropDevice();
            refused = NoError;
            device = new LauttaMediaDevice(ctx, size);
            setMedia(QMediaContent(), device);
        }

        void seekTo(qint64 ms)
        {
            if (!device) {
                setPosition(ms);
                return;
            }
            if (QMediaService *s = service()) {
                for (QObject *o : s->findChildren<QObject *>()) {
                    if (qstrcmp(o->metaObject()->className(), "QGstAppSrc") == 0)
                        QCoreApplication::sendPostedEvents(o, QEvent::MetaCall);
                }
            }
            device->hold();
            setPosition(ms);
            device->releaseLater();
        }

        void report(LauttaPlayerState &s, quint64 ask) const
        {
            s.position = position();
            s.duration = duration();
            s.state = int(state());
            s.failure = failure();
            s.status = int(mediaStatus());
            {
                QMutexLocker locker(&s.lock);
                s.error = failText;
            }
            s.answered = ask;
        }

        bool stuckLoading() const { return mediaStatus() == LoadingMedia; }

        bool recycle()
        {
            stop();
            if (stuckLoading())
                return false;
            setMedia(QMediaContent());
            delete device;
            device = nullptr;
            refused = NoError;
            failed = unplayable();
            failText.clear();
            return true;
        }

        int refused = NoError;
        int failed = NoError;
        QString failText;
        LauttaMediaDevice *device = nullptr;
    };

}}

cpp! {{
    class LauttaCall : public QEvent {
    public:
        explicit LauttaCall(std::function<void()> fn) : QEvent(type()), fn(std::move(fn)) {}
        static QEvent::Type type()
        {
            static const int t = QEvent::registerEventType();
            return static_cast<QEvent::Type>(t);
        }
        std::function<void()> fn;
    };

    class LauttaWorker : public QObject {
    public:
        std::atomic<bool> hung{false};
        QList<LauttaPlayer *> spare;

        LauttaPlayer *take() { return spare.isEmpty() ? new LauttaPlayer : spare.takeLast(); }

    protected:
        bool event(QEvent *e) override
        {
            if (e->type() != LauttaCall::type())
                return QObject::event(e);
            static_cast<LauttaCall *>(e)->fn();
            return true;
        }
    };

    static LauttaWorker *lauttaMediaStartWorker()
    {
        QThread *thread = new QThread;
        thread->setObjectName(QStringLiteral("lautta-media"));
        LauttaWorker *worker = new LauttaWorker;
        worker->moveToThread(thread);
        thread->start();
        return worker;
    }

    static LauttaWorker *&lauttaMediaCurrent()
    {
        static LauttaWorker *worker = nullptr;
        return worker;
    }

    static LauttaWorker *lauttaMediaWorker()
    {
        LauttaWorker *&worker = lauttaMediaCurrent();
        if (!worker || worker->hung)
            worker = lauttaMediaStartWorker();
        return worker;
    }

    static bool lauttaMediaFinish(LauttaWorker *worker, int waitMs)
    {
        if (!worker || worker->hung)
            return false;
        QThread *thread = worker->thread();
        QCoreApplication::postEvent(worker, new LauttaCall([worker, thread]() {
            qDeleteAll(worker->spare);
            worker->spare.clear();
            thread->quit();
        }));
        if (thread->wait(waitMs))
            return true;
        worker->hung = true;
        return false;
    }

    struct LauttaSlot {
        LauttaPlayer *player = nullptr;
    };

    class LauttaVideoService;

    struct LauttaMedia {
        LauttaWorker *worker = nullptr;
        LauttaSlot *slot = nullptr;
        std::shared_ptr<LauttaPlayerState> state;
        LauttaVideoService *service = nullptr;
        QMediaObject *source = nullptr;
        int waitMs = 0;

        void call(std::function<void()> fn) const
        {
            QCoreApplication::postEvent(worker, new LauttaCall(std::move(fn)));
        }
        bool hung() const { return worker->hung; }
        bool answers(QSemaphore &done) const
        {
            if (done.tryAcquire(1, waitMs))
                return true;
            worker->hung = true;
            return false;
        }
    };

}}

cpp! {{
    static bool lauttaMayShowFrames(int status)
    {
        return status >= QMediaPlayer::LoadedMedia && status <= QMediaPlayer::EndOfMedia;
    }

    class LauttaVideoService : public QMediaService {
    public:
        explicit LauttaVideoService(const LauttaMedia *m) : QMediaService(nullptr), m(m) {}
        ~LauttaVideoService() override
        {
            for (QMediaControl *c : QList<QMediaControl *>(held))
                releaseControl(c);
        }

        QMediaControl *requestControl(const char *name) override
        {
            if (m->hung() || qstrcmp(name, QMetaDataReaderControl_iid) == 0
                || qstrcmp(name, QMediaAvailabilityControl_iid) == 0)
                return nullptr;
            struct Answer {
                QSemaphore done;
                QMediaControl *control = nullptr;
            };
            auto answer = std::make_shared<Answer>();
            LauttaSlot *slot = m->slot;
            const QByteArray key(name);
            m->call([slot, key, answer]() {
                QMediaService *s = slot->player ? slot->player->service() : nullptr;
                answer->control = s ? s->requestControl(key.constData()) : nullptr;
                answer->done.release();
            });
            if (!m->answers(answer->done) || !answer->control)
                return nullptr;
            held << answer->control;
            return answer->control;
        }

        void releaseControl(QMediaControl *control) override
        {
            if (!held.removeOne(control) || m->hung())
                return;
            auto done = std::make_shared<QSemaphore>();
            LauttaSlot *slot = m->slot;
            m->call([slot, control, done]() {
                QMediaService *s = slot->player ? slot->player->service() : nullptr;
                if (s && !slot->player->stuckLoading())
                    s->releaseControl(control);
                done->release();
            });
            if (lauttaMayShowFrames(m->state->status))
                m->answers(*done);
        }

    private:
        const LauttaMedia *m;
        QList<QMediaControl *> held;
    };

    class LauttaVideoSource : public QMediaObject {
    public:
        explicit LauttaVideoSource(QMediaService *s) : QMediaObject(nullptr, s) {}
    };

}}

cpp! {{
    static LauttaMedia *lauttaMediaNew(int waitMs, LauttaWorker *worker)
    {
        auto *m = new LauttaMedia;
        m->worker = worker;
        m->slot = new LauttaSlot;
        m->state = std::make_shared<LauttaPlayerState>();
        m->waitMs = waitMs;
        LauttaSlot *slot = m->slot;
        m->call([slot, worker]() { slot->player = worker->take(); });
        m->service = new LauttaVideoService(m);
        m->source = new LauttaVideoSource(m->service);
        return m;
    }

    static void lauttaMediaFree(LauttaMedia *m)
    {
        LauttaSlot *slot = m->slot;
        m->call([slot]() {
            if (slot->player)
                slot->player->stop();
        });
        delete m->source;
        delete m->service;
        LauttaWorker *worker = m->worker;
        m->call([slot, worker]() {
            if (slot->player && slot->player->recycle())
                worker->spare << slot->player;
            delete slot;
        });
        delete m;
    }

    static void lauttaMediaDo(LauttaMedia *m, std::function<void(LauttaPlayer *)> fn)
    {
        if (m->hung())
            return;
        LauttaSlot *slot = m->slot;
        m->call([slot, fn]() {
            if (slot->player)
                fn(slot->player);
        });
    }

    static bool lauttaMediaAsk(LauttaMedia *m)
    {
        const quint64 asked = m->state->asked;
        if (m->state->answered != asked)
            return false;
        if (m->hung())
            return true;
        const quint64 ask = asked + 1;
        m->state->asked = ask;
        auto state = m->state;
        LauttaSlot *slot = m->slot;
        m->call([slot, state, ask]() {
            if (slot->player)
                slot->player->report(*state, ask);
            else
                state->answered = ask;
        });
        return true;
    }
}}

pub fn finish_players() {
    let wait_ms = i32::try_from(ANSWER_LIMIT.as_millis()).unwrap_or(i32::MAX);
    cpp!(unsafe [wait_ms as "int"] {
        LauttaWorker *&worker = lauttaMediaCurrent();
        lauttaMediaFinish(worker, wait_ms);
        worker = nullptr;
    });
}

async fn playable(file: Arc<dyn ReadHandle>) -> Result<Option<Arc<ReadAhead>>> {
    if nested_too_deeply(file.as_ref()).await? {
        return Ok(None);
    }
    Ok(Some(Arc::new(ReadAhead::new(file)?)))
}

struct MediaRead {
    reader: Arc<ReadAhead>,
    asked: AtomicU64,
}

const NOT_ASKED: u64 = u64::MAX;

fn reader_ptr(r: Arc<ReadAhead>) -> *mut c_void {
    Arc::into_raw(Arc::new(MediaRead {
        reader: r,
        asked: AtomicU64::new(NOT_ASKED),
    })) as *mut c_void
}

fn release_reader(ctx: *mut c_void) {
    drop(unsafe { Arc::from_raw(ctx as *const MediaRead) });
}

fn read_into(ctx: *mut c_void, device: *mut c_void, off: i64, buf: *mut u8, want: i64) -> i64 {
    let read = ManuallyDrop::new(unsafe { Arc::from_raw(ctx as *const MediaRead) });
    let (Ok(off), Ok(want)) = (u64::try_from(off), usize::try_from(want)) else {
        return -1;
    };
    if let Some(e) = read.reader.failure() {
        log::debug!("media read failed: {e}");
        return -1;
    }
    if let Some(data) = read.reader.cached(off, want) {
        let n = data.len().min(want);
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buf, n) };
        return i64::try_from(n).unwrap_or(-1);
    }
    if read.asked.swap(off, Ordering::Relaxed) == off {
        return 0;
    }
    let reader = Arc::clone(&read.reader);
    let read = Arc::downgrade(&read);
    let device = device as usize;
    spawn_then(
        async move { !reader.read(off, want).await.is_ok_and(|data| data.is_empty()) },
        move |answered| {
            let Some(read) = read.upgrade() else {
                return;
            };
            let _ = read
                .asked
                .compare_exchange(off, NOT_ASKED, Ordering::Relaxed, Ordering::Relaxed);
            if !answered {
                return;
            }
            let device = device as *mut c_void;
            cpp!(unsafe [device as "LauttaMediaDevice*"] { emit device->readyRead(); });
        },
    );
    0
}

const FORMAT_ERROR: i32 = 2;
const LOADING_MEDIA: i32 = 2;
const MEDIA_IS_PLAYLIST: i32 = 6;

fn plays_without_sound(code: i32, status: i32) -> bool {
    code == FORMAT_ERROR && (3..=7).contains(&status)
}

pub fn error_kind(code: i32, status: i32) -> &'static str {
    match code {
        0 => "",
        _ if plays_without_sound(code, status) => "NoSound",
        FORMAT_ERROR if status == LOADING_MEDIA => "",
        1 | 2 | 5 | MEDIA_IS_PLAYLIST => "NotPlayable",
        3 => "ConnectionLost",
        4 => "PermissionDenied",
        _ => "Internal",
    }
}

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

fn stuck_at_start(state: &str, position: i64, duration: i64, status: i32) -> bool {
    state == "playing" && position <= 0 && duration <= 0 && !matches!(status, STALLED | BUFFERING)
}

fn gives_up_after(polls: u32) -> bool {
    POLL.saturating_mul(polls) >= START_LIMIT
}

fn stopped_answering_after(polls: u32) -> bool {
    POLL.saturating_mul(polls) >= ANSWER_LIMIT
}

fn keeps_polling(busy: bool, state: &str, waits_to_play: bool, polls_left: u32) -> bool {
    busy || state == "playing" || waits_to_play || polls_left > 0
}

fn fallback_applies(local: bool, code: i32, status: i32) -> bool {
    !local && matches!(code, 1 | 2) && error_kind(code, status) == "NotPlayable"
}

#[derive(Default)]
struct Progress {
    done: AtomicU64,
    total: AtomicU64,
}

#[derive(QObject, Default)]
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
    mode: qt_property!(QString; NOTIFY changed),
    local: qt_property!(bool; NOTIFY changed),
    preferDownload: qt_property!(bool; WRITE setPreferDownload NOTIFY changed),
    downloading: qt_property!(bool; NOTIFY changed),
    downloadProgress: qt_property!(f64; NOTIFY changed),
    errorKind: qt_property!(QString; NOTIFY changed),
    errorMessage: qt_property!(QString; NOTIFY changed),
    changed: qt_signal!(),

    play: qt_method!(fn(&mut self)),
    pause: qt_method!(fn(&mut self)),
    stop: qt_method!(fn(&mut self)),
    seek: qt_method!(fn(&mut self, ms: f64)),
    playerErrorKind: qt_method!(fn(&self, code: i32, status: i32) -> QString),

    media: usize,
    want_play: bool,
    fell_back: bool,
    opened: bool,
    seek_once_playing: Option<i64>,
    player_position: i64,
    stuck_polls: u32,
    unanswered_polls: u32,
    reader: Option<Arc<ReadAhead>>,
    polling: bool,
    polls_left: u32,
    generation: u64,
    progress: Arc<Progress>,
}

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
            return QVariant::fromValue(static_cast<QObject *>(m->source));
        })
    }

    fn player_info(&self, what: i32) -> i64 {
        let m = self.player_ptr();
        if m.is_null() {
            return 0;
        }
        cpp!(unsafe [m as "LauttaMedia*", what as "int"] -> i64 as "qint64" {
            const LauttaPlayerState &s = *m->state;
            switch (what) {
            case 0: return s.position;
            case 1: return s.duration;
            case 2: return s.state;
            case 3: return s.failure;
            default: return s.status;
            }
        })
    }

    fn player_error_text(&self) -> QString {
        let m = self.player_ptr();
        cpp!(unsafe [m as "LauttaMedia*"] -> QString as "QString" {
            QMutexLocker locker(&m->state->lock);
            return m->state->error;
        })
    }

    fn ensure_player(&mut self) {
        if self.media != 0 && !self.player_hung() {
            return;
        }
        self.free_player();
        let wait_ms = i32::try_from(ANSWER_LIMIT.as_millis()).unwrap_or(i32::MAX);
        let m = cpp!(unsafe [wait_ms as "int"] -> *mut c_void as "LauttaMedia*" {
            return lauttaMediaNew(wait_ms, lauttaMediaWorker());
        });
        self.media = m as usize;
        self.unanswered_polls = 0;
        self.mediaObjectChanged();
    }

    fn free_player(&mut self) {
        let m = self.player_ptr();
        if !m.is_null() {
            cpp!(unsafe [m as "LauttaMedia*"] { lauttaMediaFree(m); });
            self.media = 0;
        }
    }

    fn player_hung(&self) -> bool {
        let m = self.player_ptr();
        !m.is_null() && cpp!(unsafe [m as "LauttaMedia*"] -> bool as "bool" { return m->hung(); })
    }

    fn ask_player(&mut self) {
        let m = self.player_ptr();
        if m.is_null() {
            return;
        }
        let answered = cpp!(unsafe [m as "LauttaMedia*"] -> bool as "bool" { return lauttaMediaAsk(m); });
        self.unanswered_polls = if answered { 0 } else { self.unanswered_polls + 1 };
        if stopped_answering_after(self.unanswered_polls) {
            cpp!(unsafe [m as "LauttaMedia*"] { m->worker->hung = true; });
        }
    }

    fn player_do(&self, what: i32, ms: i64) {
        let m = self.player_ptr();
        if m.is_null() {
            return;
        }
        cpp!(unsafe [m as "LauttaMedia*", what as "int", ms as "qint64"] {
            lauttaMediaDo(m, [what, ms](LauttaPlayer *p) {
                switch (what) {
                case 0: p->start(); break;
                case 1: p->pause(); break;
                case 2: p->stop(); break;
                default: p->seekTo(ms); break;
                }
            });
        });
    }

    fn wake(&mut self) {
        self.polls_left = POLLS_AFTER_WAKE;
        if self.media == 0 || self.polling {
            return;
        }
        if self.player_hung() {
            if self.stopped_answering() {
                self.changed();
            }
            return;
        }
        self.ask_player();
        self.polling = true;
        self.schedule_poll();
    }

    fn should_poll(&self) -> bool {
        let busy =
            self.loading || self.downloading || self.seek_once_playing.is_some() || self.unanswered_polls > 0;
        let waits_to_play = self.want_play && !self.opened && self.errorKind.is_empty();
        self.media != 0
            && !self.player_hung()
            && keeps_polling(busy, &self.state.to_string(), waits_to_play, self.polls_left)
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
        self.ask_player();
        if self.player_hung() {
            if self.stopped_answering() {
                self.changed();
            }
            return;
        }
        self.polls_left = self.polls_left.saturating_sub(1);
        let state = state_name(i32::try_from(self.player_info(2)).unwrap_or(0));
        let before = self.player_position;
        self.player_position = self.player_info(0);
        if let Some(ms) = due_seek(&mut self.seek_once_playing, state, before, self.player_position) {
            self.seek_player(ms);
        }
        let position = self.seek_once_playing.unwrap_or(self.player_position) as f64;
        let duration = self.player_info(1) as f64;
        let code = i32::try_from(self.player_info(3)).unwrap_or(0);
        let status = i32::try_from(self.player_info(4)).unwrap_or(0);
        let mut changed = position != self.position || duration != self.duration;
        changed |= state != self.state.to_string();
        self.position = position;
        self.duration = duration;
        self.state = qstr(state);
        self.playing = state == "playing";
        let stuck = self.opened && stuck_at_start(state, self.player_position, duration as i64, status);
        self.stuck_polls = if stuck { self.stuck_polls + 1 } else { 0 };
        if let Some(e) = self.opened.then(|| self.read_failure()).flatten() {
            changed |= self.read_failed(&e);
        } else if code != 0 && self.opened {
            changed |= self.player_failed(code, status);
        } else if gives_up_after(self.stuck_polls) && self.errorKind.is_empty() {
            changed |= self.never_started();
        }
        if self.downloading {
            changed |= self.update_progress();
        }
        if changed {
            self.changed();
        }
    }

    fn stopped_answering(&mut self) -> bool {
        let was = (self.state.to_string(), self.errorKind.to_string());
        self.want_play = false;
        self.playing = false;
        self.state = qstr("stopped");
        self.errorKind = qstr("NotPlayable");
        self.errorMessage = QString::default();
        was != ("stopped".to_string(), "NotPlayable".to_string())
    }

    fn never_started(&mut self) -> bool {
        self.stop();
        self.errorKind = qstr("NotPlayable");
        self.errorMessage = QString::default();
        true
    }

    fn update_progress(&mut self) -> bool {
        let done = self.progress.done.load(Ordering::Relaxed) as f64;
        let total = self.progress.total.load(Ordering::Relaxed) as f64;
        let value = if total > 0.0 {
            (done / total).min(1.0)
        } else {
            -1.0
        };
        let changed = value != self.downloadProgress;
        self.downloadProgress = value;
        changed
    }

    fn player_failed(&mut self, code: i32, status: i32) -> bool {
        if self.mode.to_string() == "stream" && !self.fell_back && fallback_applies(self.local, code, status)
        {
            self.fell_back = true;
            self.start_download();
            return true;
        }
        let kind = qstr(error_kind(code, status));
        if kind == self.errorKind {
            return false;
        }
        self.errorKind = kind;
        self.errorMessage = self.player_error_text();
        true
    }

    fn read_failure(&self) -> Option<Error> {
        self.reader.as_ref().and_then(|r| r.failure())
    }

    fn read_failed(&mut self, e: &Error) -> bool {
        let kind = qstr(e.kind.name());
        if kind == self.errorKind {
            return false;
        }
        self.errorKind = kind;
        self.errorMessage = qstr(&e.message);
        self.stop();
        true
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
        self.generation += 1;
        self.fell_back = false;
        self.opened = false;
        self.seek_once_playing = None;
        self.position = 0.0;
        self.duration = 0.0;
        self.local = false;
        self.reader = None;
        self.errorKind = QString::default();
        self.errorMessage = QString::default();
        self.downloading = false;
        self.downloadProgress = 0.0;
        if parse_uri(&self.uri).is_none() {
            self.changed();
            return;
        }
        self.ensure_player();
        self.open();
        self.wake();
    }

    fn setPreferDownload(&mut self, on: bool) {
        if self.preferDownload == on {
            return;
        }
        self.preferDownload = on;
        if on && self.opened && self.mode.to_string() == "stream" {
            self.fell_back = true;
            self.start_download();
        }
        self.changed();
    }

    fn open(&mut self) {
        let (Some(core), Some(uri)) = (core(), parse_uri(&self.uri)) else {
            return;
        };
        self.local = core.locations.to_local_path(&uri).is_some();
        if self.preferDownload {
            self.start_download();
            return;
        }
        self.loading = true;
        self.mode = qstr("stream");
        self.changed();
        let gen = self.generation;
        run_then(
            self,
            async move {
                let reader = playable(core.open_reader(&uri).await?).await?;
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
        self.reader = Some(Arc::clone(&reader));
        let ctx = reader_ptr(reader);
        let m = self.player_ptr();
        cpp!(unsafe [m as "LauttaMedia*", ctx as "void*", size as "qint64"] {
            lauttaMediaDo(m, [ctx, size](LauttaPlayer *p) { p->stream(ctx, size); });
        });
        self.opened = true;
        if self.want_play {
            self.play();
        }
        self.wake();
    }

    fn start_download(&mut self) {
        let (Some(core), Some(uri)) = (core(), parse_uri(&self.uri)) else {
            return;
        };
        self.mode = qstr("download");
        self.downloading = true;
        self.loading = false;
        self.downloadProgress = -1.0;
        self.errorKind = QString::default();
        self.progress = Arc::new(Progress::default());
        let progress = Arc::clone(&self.progress);
        let sink: ProgressSink = Arc::new(move |done, total| {
            progress.done.store(done, Ordering::Relaxed);
            progress.total.store(total.unwrap_or(0), Ordering::Relaxed);
        });
        self.wake();
        let gen = self.generation;
        run_then(
            self,
            async move {
                core.note_viewed(&uri, RecentKind::Previewed);
                let path = core.download_for_playback(&uri, sink).await?;
                playable(Arc::from(read_file(path).await?)).await
            },
            move |me, res| {
                if me.generation != gen {
                    return;
                }
                me.downloading = false;
                if res.as_ref().is_ok_and(Option::is_some) {
                    me.downloadProgress = 1.0;
                }
                me.opened_with(res);
                me.changed();
            },
        );
    }

    fn opened_with(&mut self, res: Result<Option<Arc<ReadAhead>>>) {
        match res {
            Ok(Some(reader)) => {
                self.errorKind = QString::default();
                self.errorMessage = QString::default();
                self.attach(reader);
            }
            Ok(None) => {
                self.errorKind = qstr("NotPlayable");
                self.errorMessage = qstr("media nested too deeply to play");
            }
            Err(e) => {
                self.errorKind = qstr(e.kind.name());
                self.errorMessage = qstr(&e.message);
            }
        }
    }

    fn play(&mut self) {
        self.want_play = true;
        if self.opened {
            self.player_do(0, 0);
        }
        self.wake();
    }

    fn pause(&mut self) {
        self.want_play = false;
        self.player_do(1, 0);
        self.wake();
    }

    fn stop(&mut self) {
        self.want_play = false;
        self.player_do(2, 0);
        self.wake();
    }

    fn seek(&mut self, ms: f64) {
        if self.media == 0 {
            return;
        }
        self.wake();
        let ms = ms.max(0.0) as i64;
        if waits_for_playback(self.opened, &self.state.to_string()) {
            self.seek_once_playing = Some(ms);
            self.position = ms as f64;
            self.changed();
            return;
        }
        self.seek_player(ms);
    }

    fn seek_player(&self, ms: i64) {
        self.player_do(3, ms);
    }
}

impl Drop for MediaSource {
    fn drop(&mut self) {
        self.free_player();
    }
}

#[cfg(test)]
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
        assert!(!keeps_polling(false, "paused", false, 0), "paused");
        assert!(!keeps_polling(false, "stopped", false, 0), "ended or stopped");
        assert!(keeps_polling(false, "playing", false, 0));
        assert!(
            keeps_polling(true, "stopped", false, 0),
            "loading, downloading or a seek waits"
        );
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
        let polls = u32::try_from(START_LIMIT.as_millis() / POLL.as_millis()).unwrap();
        assert!(!gives_up_after(polls - 1));
        assert!(gives_up_after(polls));
    }

    #[test]
    fn errors_map_to_app_kinds() {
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
        for status in [3, 4, 5, 6, 7] {
            assert_eq!(error_kind(2, status), "NoSound", "status {status}");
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
    fn a_stream_taken_for_a_playlist_is_not_playable_and_not_downloaded() {
        for status in [1, 2, 3, 6, 8] {
            assert_eq!(error_kind(6, status), "NotPlayable", "status {status}");
            assert!(!fallback_applies(false, 6, status), "status {status}");
        }
    }

    fn memory_reader(name: &str, data: &[u8]) -> Arc<ReadAhead> {
        use lautta_core::provider::memory::MemoryProvider;
        use lautta_core::provider::{Lane, Provider};
        let rt = crate::runtime::handle();
        let mem = MemoryProvider::default();
        mem.add_file(name, data, 0);
        let path = lautta_core::vpath::VPath::parse(name.as_bytes()).unwrap();
        Arc::new(rt.block_on(async {
            let h = mem.open_read(&path, Lane::Interactive).await.unwrap();
            ReadAhead::new(Arc::from(h)).unwrap()
        }))
    }

    fn own_media(wait: Duration) -> *mut c_void {
        app();
        let wait_ms = i32::try_from(wait.as_millis()).unwrap();
        cpp!(unsafe [wait_ms as "int"] -> *mut c_void as "LauttaMedia*" {
            return lauttaMediaNew(wait_ms, lauttaMediaStartWorker());
        })
    }

    fn settled(m: *mut c_void) -> bool {
        cpp!(unsafe [m as "LauttaMedia*"] -> bool as "bool" {
            auto done = std::make_shared<QSemaphore>();
            m->call([done]() { done->release(); });
            return done->tryAcquire(1, 10000);
        })
    }

    struct Gate(*mut c_void);

    impl Gate {
        fn shut(m: *mut c_void) -> Gate {
            let gate = cpp!(unsafe [m as "LauttaMedia*"] -> *mut c_void as "QSemaphore*" {
                auto *gate = new QSemaphore;
                auto *inside = new QSemaphore;
                m->call([gate, inside]() {
                    inside->release();
                    gate->acquire();
                    delete gate;
                });
                const bool in = inside->tryAcquire(1, 10000);
                delete inside;
                return in ? gate : nullptr;
            });
            assert!(!gate.is_null(), "the media thread took the gate");
            Gate(gate)
        }
    }

    impl Drop for Gate {
        fn drop(&mut self) {
            let gate = self.0;
            cpp!(unsafe [gate as "QSemaphore*"] { gate->release(); });
        }
    }

    struct Ending(*mut c_void);

    impl Ending {
        fn of(m: *mut c_void) -> Ending {
            Ending(cpp!(unsafe [m as "LauttaMedia*"] -> *mut c_void as "LauttaWorker*" { return m->worker; }))
        }
    }

    impl Drop for Ending {
        fn drop(&mut self) {
            let worker = self.0;
            let ended = cpp!(unsafe [worker as "LauttaWorker*"] -> bool as "bool" {
                worker->hung = false;
                return lauttaMediaFinish(worker, 10000);
            });
            assert!(ended, "the media thread ran out before the test ends");
        }
    }

    fn source_of(m: *mut c_void) -> MediaSource {
        let mut source = MediaSource::default();
        source.media = m as usize;
        source
    }

    #[test]
    fn the_player_reports_a_playlist_guess_of_its_current_stream_as_a_failure() {
        let ctx = reader_ptr(memory_reader("a.aac", &[0xffu8; 1000]));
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
            LauttaPlayer *p = new LauttaPlayer;
            p->follow(&control);
            QStringList steps;
            steps << QString::number(p->failure());
            emit control.error(QMediaPlayer::ResourceError, QStringLiteral("other"));
            steps << QString::number(p->failure());
            emit control.error(QMediaPlayer::MediaIsPlaylist, QStringLiteral("Media is loaded as a playlist"));
            steps << QString::number(p->failure());
            QCoreApplication::processEvents();
            steps << QString::number(p->failure());
            p->stream(ctx, 1000);
            steps << QString::number(p->failure());
            delete p;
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
        let m = own_media(ANSWER_LIMIT);
        let _end = Ending::of(m);
        cpp!(unsafe [m as "LauttaMedia*"] {
            lauttaMediaDo(m, [](LauttaPlayer *p) { p->controlFailed(QMediaPlayer::MediaIsPlaylist); });
        });
        let mut source = source_of(m);
        source.ask_player();
        assert!(settled(m));
        assert_eq!(source.player_info(3), 6);
        assert_eq!(error_kind(source.player_info(3) as i32, 2), "NotPlayable");
    }

    #[test]
    fn the_player_lives_on_the_media_thread_not_the_callers() {
        let m = own_media(ANSWER_LIMIT);
        let _end = Ending::of(m);
        assert!(settled(m));
        let (own, caller) = cpp!(unsafe [m as "LauttaMedia*"] -> (bool, bool) as "std::pair<bool, bool>" {
            QThread *home = m->slot->player->thread();
            return std::make_pair(home == m->worker->thread(), home == QThread::currentThread());
        });
        assert!(own, "the player was made on the media thread");
        assert!(!caller, "not on the thread that asked for it");
        drop(source_of(m));
    }

    #[test]
    fn a_player_that_stops_answering_is_given_up_and_the_next_file_gets_a_new_one() {
        let m = own_media(ANSWER_LIMIT);
        let _end = Ending::of(m);
        let mut source = source_of(m);
        source.opened = true;
        source.want_play = true;
        source.state = qstr("playing");
        source.playing = true;
        let gate = Gate::shut(m);
        source.poll();
        let polls = u32::try_from(ANSWER_LIMIT.as_millis() / POLL.as_millis()).unwrap();
        for _ in 0..polls - 1 {
            source.poll();
        }
        assert!(!source.player_hung(), "still within the limit");
        assert!(source.errorKind.is_empty());
        source.poll();
        assert!(source.player_hung(), "no answer for the whole limit");
        assert_eq!(source.errorKind.to_string(), "NotPlayable");
        assert_eq!(source.state.to_string(), "stopped");
        assert!(!source.playing && !source.want_play);
        assert!(!source.should_poll(), "a hung player is not watched");
        source.ensure_player();
        assert_ne!(source.media, m as usize, "a hung player is replaced");
        assert!(!source.player_hung());
        assert!(settled(source.player_ptr()), "the new player answers");
        drop(source);
        finish_players();
        drop(gate);
    }

    #[test]
    fn a_player_that_stops_answering_before_it_ever_plays_is_still_given_up() {
        let m = own_media(ANSWER_LIMIT);
        let _end = Ending::of(m);
        let mut source = source_of(m);
        source.opened = true;
        source.want_play = true;
        let gate = Gate::shut(m);
        source.polls_left = POLLS_AFTER_WAKE;
        source.ask_player();
        let mut polls = 0;
        while source.should_poll() && polls < 100 {
            source.poll();
            polls += 1;
        }
        assert!(
            source.player_hung(),
            "watched until the limit, after {polls} polls"
        );
        assert_eq!(source.errorKind.to_string(), "NotPlayable");
        drop(gate);
        drop(source);
    }

    #[test]
    fn a_tap_on_a_player_found_hung_elsewhere_shows_it_cannot_play() {
        let m = own_media(ANSWER_LIMIT);
        let _end = Ending::of(m);
        let mut source = source_of(m);
        source.opened = true;
        source.state = qstr("playing");
        source.playing = true;
        cpp!(unsafe [m as "LauttaMedia*"] { m->worker->hung = true; });
        source.play();
        assert_eq!(source.errorKind.to_string(), "NotPlayable");
        assert_eq!(source.state.to_string(), "stopped");
        assert!(!source.playing && !source.want_play);
        assert!(!source.polling, "nothing is scheduled");
        assert!(!source.should_poll(), "even right after a tap");
    }

    #[test]
    fn a_video_output_gets_nothing_from_a_player_that_does_not_answer() {
        let m = own_media(Duration::from_millis(50));
        let _end = Ending::of(m);
        let gate = Gate::shut(m);
        let (got, hung) = cpp!(unsafe [m as "LauttaMedia*"] -> (bool, bool) as "std::pair<bool, bool>" {
            QMediaControl *c = m->source->service()->requestControl("org.qt-project.qt.videorenderercontrol/5.0");
            return std::make_pair(c != nullptr, m->hung());
        });
        assert!(!got);
        assert!(hung, "the media thread is marked hung");
        drop(gate);
        drop(source_of(m));
    }

    #[test]
    fn at_exit_the_media_thread_ends_after_the_players_freed_before() {
        let m = own_media(ANSWER_LIMIT);
        assert!(settled(m));
        let (worker, player) = cpp!(unsafe [m as "LauttaMedia*"] -> (*mut c_void, *mut c_void) as "std::pair<LauttaWorker *, QPointer<QObject> *>" {
            return std::make_pair(m->worker, new QPointer<QObject>(m->slot->player));
        });
        drop(source_of(m));
        let (finished, ended, freed) = cpp!(unsafe [worker as "LauttaWorker*", player as "QPointer<QObject>*"] -> (bool, bool, bool) as "std::tuple<bool, bool, bool>" {
            QThread *thread = worker->thread();
            const bool finished = lauttaMediaFinish(worker, 10000);
            const bool freed = player->isNull();
            delete player;
            return std::make_tuple(finished, thread->isFinished(), freed);
        });
        assert!(finished && ended, "the thread ran out");
        assert!(freed, "after the player was freed");
    }

    #[test]
    fn a_freed_player_serves_the_next_file_on_its_thread() {
        let m = own_media(ANSWER_LIMIT);
        assert!(settled(m));
        let (worker, first) = cpp!(unsafe [m as "LauttaMedia*"] -> (*mut c_void, *mut c_void) as "std::pair<LauttaWorker *, QPointer<QObject> *>" {
            return std::make_pair(m->worker, new QPointer<QObject>(m->slot->player));
        });
        drop(source_of(m));
        let wait_ms = i32::try_from(ANSWER_LIMIT.as_millis()).unwrap();
        let next = cpp!(unsafe [wait_ms as "int", worker as "LauttaWorker*"] -> *mut c_void as "LauttaMedia*" {
            return lauttaMediaNew(wait_ms, worker);
        });
        let _end = Ending::of(next);
        assert!(settled(next));
        let (kept, again) = cpp!(unsafe [next as "LauttaMedia*", first as "QPointer<QObject>*"] -> (bool, bool) as "std::pair<bool, bool>" {
            const bool kept = !first->isNull();
            const bool again = first->data() == next->slot->player;
            delete first;
            return std::make_pair(kept, again);
        });
        assert!(kept, "a freed player is never destroyed while the app runs");
        assert!(again, "it is handed out for the next file");
        drop(source_of(next));
    }

    #[test]
    fn a_player_handed_back_forgets_the_last_files_stream_and_failure() {
        let ctx = reader_ptr(memory_reader("a.mov", &[0u8; 1000]));
        app();
        let steps = cpp!(unsafe [ctx as "void*"] -> QString as "QString" {
            QStringList steps;
            LauttaPlayer *p = new LauttaPlayer;
            p->stream(ctx, 1000);
            emit p->error(QMediaPlayer::FormatError);
            steps << QString::number(p->failure());
            steps << QString::number(p->recycle());
            steps << QString::number(p->failure()) << QString::number(p->device != nullptr);
            p->controlFailed(QMediaPlayer::MediaIsPlaylist);
            steps << QString::number(p->failure());
            p->recycle();
            steps << QString::number(p->failure());
            delete p;
            return steps.join(QLatin1Char(' '));
        });
        assert_eq!(
            steps.to_string(),
            "2 1 5 0 6 5",
            "no backend here: a fresh player cannot play"
        );
    }

    #[test]
    fn a_tap_on_play_clears_the_last_failure_before_the_next_answer() {
        let m = own_media(ANSWER_LIMIT);
        let _end = Ending::of(m);
        cpp!(unsafe [m as "LauttaMedia*"] {
            lauttaMediaDo(m, [](LauttaPlayer *p) { emit p->error(QMediaPlayer::FormatError); });
        });
        let mut source = source_of(m);
        let gate = Gate::shut(m);
        source.player_do(0, 0);
        source.ask_player();
        drop(gate);
        assert!(settled(m));
        assert_eq!(
            source.player_info(3),
            0,
            "the tap's own answer comes after this one"
        );
    }

    #[test]
    fn at_exit_a_media_thread_that_does_not_answer_is_left_behind() {
        let m = own_media(ANSWER_LIMIT);
        let gate = Gate::shut(m);
        let (finished, hung) = cpp!(unsafe [m as "LauttaMedia*"] -> (bool, bool) as "std::pair<bool, bool>" {
            const bool finished = lauttaMediaFinish(m->worker, 50);
            return std::make_pair(finished, m->hung());
        });
        assert!(!finished, "the thread is still stuck");
        assert!(hung, "and marked so");
        drop(gate);
        let again = cpp!(unsafe [m as "LauttaMedia*"] -> bool as "bool" {
            m->worker->thread()->wait(10000);
            return lauttaMediaFinish(m->worker, 10000);
        });
        assert!(!again, "a thread once stuck is not counted as finished");
    }

    #[test]
    fn a_video_output_is_given_up_without_waiting_unless_frames_may_be_on_screen() {
        let shown = cpp!(unsafe [] -> QString as "QString" {
            QStringList out;
            for (int s = QMediaPlayer::UnknownMediaStatus; s <= QMediaPlayer::InvalidMedia; ++s)
                out << QString::number(lauttaMayShowFrames(s));
            return out.join(QLatin1Char(' '));
        });
        assert_eq!(
            shown.to_string(),
            "0 0 0 1 1 1 1 1 0",
            "unknown, none, loading: no frames; loaded to end: frames; invalid: none"
        );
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
                Err(Error::new(
                    lautta_core::error::ErrorKind::ConnectionLost,
                    "handle closed",
                ))
            }
        }
        let reader = Arc::new(ReadAhead::new(Arc::new(Lost)).unwrap());
        let m = own_media(ANSWER_LIMIT);
        let _end = Ending::of(m);
        let mut source = source_of(m);
        source.attach(Arc::clone(&reader));
        assert!(settled(m));
        let streams = cpp!(unsafe [m as "LauttaMedia*"] -> bool as "bool" {
            return m->slot->player->device != nullptr;
        });
        assert!(streams, "the player on the media thread got the stream");
        source.poll();
        assert_eq!(source.errorKind.to_string(), "NotPlayable", "no backend here");
        let device = new_device(reader_ptr(reader), 10_000);
        assert_eq!(read_at(device, 0, 100).0, 0, "the file is asked, nothing yet");
        assert!(wait_ready(device, 1), "the device says when the answer is in");
        assert_eq!(read_at(device, 0, 100).0, -1, "the read failed");
        free_device(device);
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
        assert!(!source.read_failed(&Error::new(
            lautta_core::error::ErrorKind::ConnectionLost,
            "again"
        )));
    }

    #[test]
    fn states_have_names() {
        assert_eq!(state_name(0), "stopped");
        assert_eq!(state_name(1), "playing");
        assert_eq!(state_name(2), "paused");
        assert_eq!(state_name(7), "stopped");
    }

    #[test]
    fn only_device_failures_fall_back_to_a_download() {
        assert!(fallback_applies(false, 1, 8) && fallback_applies(false, 2, 8));
        assert!(
            !fallback_applies(false, 3, 8)
                && !fallback_applies(false, 4, 8)
                && !fallback_applies(false, 5, 8)
        );
    }

    #[test]
    fn a_stream_without_sound_or_still_loading_is_not_downloaded() {
        assert!(
            !fallback_applies(false, 2, 6),
            "a download lacks the same decoder"
        );
        assert!(!fallback_applies(false, 2, 2), "wait for loading to decide");
    }

    #[test]
    fn a_device_file_is_never_copied_to_play_it() {
        assert!(!fallback_applies(true, 1, 8) && !fallback_applies(true, 2, 8));
    }

    #[test]
    fn the_device_reads_through_the_reader() {
        use lautta_core::provider::memory::MemoryProvider;
        use lautta_core::provider::{Lane, Provider};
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
        asked: std::sync::Mutex<Vec<u64>>,
        called: std::sync::Condvar,
        gate: tokio::sync::Semaphore,
        answered: std::sync::atomic::AtomicBool,
    }

    impl Paced {
        fn new(size: u64, end: u64) -> Arc<Paced> {
            Paced::gated(size, end, tokio::sync::Semaphore::MAX_PERMITS)
        }

        fn gated(size: u64, end: u64, permits: usize) -> Arc<Paced> {
            Arc::new(Paced {
                size,
                end,
                asked: Default::default(),
                called: Default::default(),
                gate: tokio::sync::Semaphore::new(permits),
                answered: Default::default(),
            })
        }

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
        let file = Paced::new(12 << 20, 12 << 20);
        let ctx = reader_ptr(Arc::new(ReadAhead::new(file.clone()).unwrap()));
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

    #[test]
    fn a_read_across_two_cached_pieces_comes_back_whole() {
        let file = Paced::new(12 << 20, 12 << 20);
        let ctx = reader_ptr(Arc::new(ReadAhead::new(file.clone()).unwrap()));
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
        let file = Paced::new(1000, 500);
        let ctx = reader_ptr(Arc::new(ReadAhead::new(file.clone()).unwrap()));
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
        let file = Paced::gated(1000, 1000, 0);
        let ctx = reader_ptr(Arc::new(ReadAhead::new(file.clone()).unwrap()));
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
        let file = Paced::gated(1000, 1000, 0);
        let ctx = reader_ptr(Arc::new(ReadAhead::new(file.clone()).unwrap()));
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
}
