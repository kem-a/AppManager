//! What Vala signals did in the core. Handlers run on the thread that emits;
//! connect_local moves the call to the main thread, where windows live.

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

type Handler<T> = Arc<dyn Fn(T) + Send + Sync>;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    // Main thread closures are not Send, so a handler only carries their id.
    static LOCAL: RefCell<HashMap<u64, Rc<dyn Any>>> = RefCell::new(HashMap::new());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandlerId(u64);

pub struct Signal<T> {
    handlers: Mutex<Vec<(u64, Handler<T>)>>,
}

impl<T> Default for Signal<T> {
    fn default() -> Self {
        Signal {
            handlers: Mutex::new(Vec::new()),
        }
    }
}

impl<T: Clone + Send + 'static> Signal<T> {
    /// The handler runs on the emitting thread, before emit () returns.
    pub fn connect(&self, handler: impl Fn(T) + Send + Sync + 'static) -> HandlerId {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        self.lock().push((id, Arc::new(handler)));
        HandlerId(id)
    }

    /// Call on the main thread. The handler runs there too: at once when the
    /// signal is emitted there, otherwise from the main loop.
    pub fn connect_local(&self, handler: impl Fn(T) + 'static) -> HandlerId {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let handler: Rc<dyn Fn(T)> = Rc::new(handler);
        LOCAL.with_borrow_mut(|local| local.insert(id, Rc::new(handler)));
        let main = std::thread::current().id();
        let run = move |value: T| {
            let handler = LOCAL.with_borrow(|local| local.get(&id).cloned());
            if let Some(handler) = handler
                .as_ref()
                .and_then(|h| h.downcast_ref::<Rc<dyn Fn(T)>>())
            {
                handler(value);
            }
        };
        self.lock().push((
            id,
            Arc::new(move |value: T| {
                if std::thread::current().id() == main {
                    run(value);
                } else {
                    glib::idle_add_once(move || run(value));
                }
            }),
        ));
        HandlerId(id)
    }

    pub fn disconnect(&self, id: HandlerId) {
        self.lock().retain(|(handler, _)| *handler != id.0);
        LOCAL.with_borrow_mut(|local| local.remove(&id.0));
    }

    pub fn emit(&self, value: T) {
        // Copied first: a handler may connect or disconnect.
        let handlers: Vec<Handler<T>> = self.lock().iter().map(|(_, h)| h.clone()).collect();
        for handler in handlers {
            handler(value.clone());
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(u64, Handler<T>)>> {
        self.handlers.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
