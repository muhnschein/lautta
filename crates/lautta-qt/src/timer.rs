// SPDX-License-Identifier: LGPL-2.1-or-later

use cpp::cpp;
use qmetaobject::QObject;
use std::ffi::c_void;
use std::time::Duration;

cpp! {{
    #include <QtCore/QCoreApplication>
    #include <QtCore/QTimer>
}}

type Fire = Box<dyn FnOnce()>;

pub fn single_shot(after: Duration, func: impl FnOnce() + 'static) {
    let ms = i32::try_from(after.as_millis()).unwrap_or(i32::MAX);
    let fire: Box<Fire> = Box::new(Box::new(func));
    let raw = Box::into_raw(fire).cast::<c_void>();
    cpp!(unsafe [ms as "int", raw as "void*"] {
        QTimer::singleShot(ms, [raw]() {
            rust!(Lautta_timer_fire [raw: *mut c_void as "void*"] { fire_once(raw); });
        });
    });
}

pub fn after<O: QObject + 'static>(me: &O, wait: Duration, func: impl FnOnce(&mut O) + 'static) {
    let done = crate::runtime::answer_mut(me, |me, ()| func(me));
    single_shot(wait, move || done(()));
}

fn fire_once(raw: *mut c_void) {
    let fire = unsafe { Box::from_raw(raw.cast::<Fire>()) };
    fire();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn app() {
        cpp!(unsafe [] {
            static int count = 1;
            static char arg0[] = "timer";
            static char *args[] = {arg0, nullptr};
            if (QCoreApplication::instance() == nullptr) {
                new QCoreApplication(count, args);
            }
        });
    }

    fn run_until_quit() {
        cpp!(unsafe [] {
            QTimer::singleShot(10000, QCoreApplication::instance(), &QCoreApplication::quit);
            QCoreApplication::exec();
        });
    }

    fn quit() {
        cpp!(unsafe [] { QCoreApplication::exit(0); });
    }

    #[test]
    fn timers_fire_in_the_order_of_their_delays_below_a_second() {
        own_process!();
        app();
        let fired = Rc::new(RefCell::new(Vec::new()));
        let later = fired.clone();
        single_shot(Duration::from_millis(300), move || {
            later.borrow_mut().push("300 ms");
            quit();
        });
        let sooner = fired.clone();
        single_shot(Duration::from_millis(100), move || {
            sooner.borrow_mut().push("100 ms")
        });
        run_until_quit();
        assert_eq!(*fired.borrow(), ["100 ms", "300 ms"]);
    }
}
