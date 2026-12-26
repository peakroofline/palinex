//! Data for the screens. A view asks for a path with `App::query` on every
//! build and gets what is known now. The request runs off the UI thread, also
//! the JSON decoding. The answer wakes the window once.

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::Method;
use rune::{Tx, Waker};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::runtime::Handle;

use crate::App;

#[derive(Debug, Clone, PartialEq)]
pub struct ApiError {
    /// 0 when the request did not reach a route.
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

type Update = Box<dyn FnOnce(&mut App, &mut Tx) + Send>;

/// Work from other threads that waits for the UI thread.
#[derive(Default)]
struct Inbox {
    waiting: Mutex<Vec<Update>>,
    waker: OnceLock<Waker>,
}

/// Sends work to the UI thread from anywhere. Cheap to clone.
#[derive(Clone, Default)]
pub struct Mailbox(Arc<Inbox>);

impl Mailbox {
    pub fn send(&self, update: impl FnOnce(&mut App, &mut Tx) + Send + 'static) {
        self.0.waiting.lock().unwrap().push(Box::new(update));
        if let Some(waker) = self.0.waker.get() {
            waker();
        }
    }

    pub fn set_waker(&self, waker: Waker) {
        let _ = self.0.waker.set(waker);
        // An answer can arrive before the window is there.
        if let Some(waker) = self.0.waker.get()
            && !self.0.waiting.lock().unwrap().is_empty()
        {
            waker();
        }
    }

    pub(crate) fn take(&self) -> Vec<Update> {
        std::mem::take(&mut *self.0.waiting.lock().unwrap())
    }
}

#[derive(Clone)]
enum Link {
    /// The engine did not start yet. Requests wait.
    Waiting,
    Ready {
        router: Router,
        runtime: Handle,
    },
}

struct Entry {
    data: Option<Rc<dyn Any>>,
    error: Option<ApiError>,
    /// A request runs. Its answer counts only when the numbers match.
    running: Option<u64>,
    /// The data is an older report and the newer one loads.
    older: bool,
    stale: bool,
    used: Cell<Instant>,
}

pub struct Api {
    link: Link,
    pub mailbox: Mailbox,
    /// By type too: two screens can read other fields of the same path.
    entries: RefCell<HashMap<TypeId, HashMap<String, Entry>>>,
    next: Cell<u64>,
    changes: Cell<u64>,
    /// Previews and tests wait for each answer, so their first frame is full.
    blocking: bool,
}

/// What is known about one path now.
pub struct Query<T> {
    /// Old data stays while a newer answer loads.
    pub data: Option<Rc<T>>,
    pub error: Option<ApiError>,
    pub loading: bool,
}

impl<T> Query<T> {
    /// No data and no error yet: show a skeleton.
    pub fn first_load(&self) -> bool {
        self.data.is_none() && self.error.is_none()
    }
}

fn decode<T: DeserializeOwned>(status: u16, bytes: &[u8]) -> Result<T, ApiError> {
    if !(200..300).contains(&status) {
        let text = String::from_utf8_lossy(bytes);
        let reason = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("error")?.as_str().map(str::to_string));
        let short: String = text.chars().take(240).collect();
        return Err(ApiError {
            status,
            message: reason.unwrap_or(short),
        });
    }
    // Some routes answer 204 without a body.
    let bytes = if bytes.is_empty() { b"null" } else { bytes };
    serde_json::from_slice(bytes).map_err(|e| ApiError {
        status,
        message: format!("The answer was not as expected: {e}"),
    })
}

impl Api {
    pub fn waiting() -> Self {
        Self {
            link: Link::Waiting,
            mailbox: Mailbox::default(),
            entries: RefCell::default(),
            next: Cell::new(1),
            changes: Cell::new(0),
            blocking: false,
        }
    }

    pub fn connected(router: Router, runtime: Handle) -> Self {
        Self {
            link: Link::Ready { router, runtime },
            ..Self::waiting()
        }
    }

    /// Each request ends before `query` returns.
    pub fn blocking(router: Router, runtime: Handle) -> Self {
        Self {
            blocking: true,
            ..Self::connected(router, runtime)
        }
    }

    pub fn connect(&mut self, router: Router, runtime: Handle) {
        self.link = Link::Ready { router, runtime };
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.link, Link::Ready { .. })
    }

    fn changed(&self) {
        self.changes.set(self.changes.get() + 1);
    }

    /// Grows when an answer arrives or `refresh` runs.
    pub(crate) fn revision(&self) -> u64 {
        self.changes.get()
    }

    pub(crate) fn query<T: DeserializeOwned + Send + 'static>(&self, path: &str) -> Query<T> {
        let start = {
            let entries = self.entries.borrow();
            entries
                .get(&TypeId::of::<T>())
                .and_then(|e| e.get(path))
                .is_none_or(|e| {
                    e.running.is_none() && (e.stale || (e.data.is_none() && e.error.is_none()))
                })
        };
        if start && self.is_connected() {
            self.fetch::<T>(path);
        }
        let mut entries = self.entries.borrow_mut();
        let Some(entry) = entries
            .get_mut(&TypeId::of::<T>())
            .and_then(|e| e.get_mut(path))
        else {
            return Query {
                data: None,
                error: None,
                loading: true,
            };
        };
        entry.used.set(Instant::now());
        let data = entry
            .data
            .clone()
            .and_then(|data| data.downcast::<T>().ok());
        Query {
            data,
            error: entry.error.clone(),
            loading: entry.running.is_some(),
        }
    }

    /// What is cached for a path, without a request.
    pub(crate) fn peek<T: 'static>(&self, path: &str) -> Option<Rc<T>> {
        let entries = self.entries.borrow();
        let entry = entries.get(&TypeId::of::<T>())?.get(path)?;
        entry.used.set(Instant::now());
        entry.data.clone()?.downcast().ok()
    }

    fn fetch<T: DeserializeOwned + Send + 'static>(&self, path: &str) {
        let Link::Ready { router, runtime } = &self.link else {
            return;
        };
        let number = self.next.replace(self.next.get() + 1);
        {
            let mut entries = self.entries.borrow_mut();
            let entry = entries
                .entry(TypeId::of::<T>())
                .or_default()
                .entry(path.to_string())
                .or_insert_with(|| Entry {
                    data: None,
                    error: None,
                    running: None,
                    older: false,
                    stale: false,
                    used: Cell::new(Instant::now()),
                });
            entry.running = Some(number);
            entry.older = false;
            entry.stale = false;
        }
        let (router, path) = (router.clone(), path.to_string());
        // `last=1` asks for the stored report only. A new one takes much memory,
        // so such a request never makes one.
        let stored_only = path.contains("last=1");
        let newer = match stored_only {
            true => path.clone(),
            false => format!(
                "{path}{}fresh=1",
                if path.contains('?') { '&' } else { '?' }
            ),
        };
        if self.blocking {
            // Straight to the newest report, so that a preview shows no older one.
            let (status, bytes) = runtime.block_on(palinex_core::inproc::call(
                router,
                Method::GET,
                &newer,
                None,
            ));
            self.land::<T>(&path, number, decode::<T>(status, &bytes), false);
            return;
        }
        let mailbox = self.mailbox.clone();
        runtime.spawn(async move {
            let (status, bytes, older) =
                palinex_core::inproc::call_report(router.clone(), Method::GET, &path, None).await;
            let older = older && !stored_only;
            let (answer, place) = (decode::<T>(status, &bytes), path.clone());
            mailbox.send(move |app, _| app.api.land(&place, number, answer, older));
            if older {
                let (status, bytes) =
                    palinex_core::inproc::call(router, Method::GET, &newer, None).await;
                let answer = decode::<T>(status, &bytes);
                mailbox.send(move |app, _| match answer {
                    Ok(answer) => app.api.land(&path, number, Ok(answer), false),
                    // The older report stays on the screen.
                    Err(_) => app.api.stop::<T>(&path, number),
                });
            }
        });
    }

    /// `more`: a newer answer to the same request follows.
    fn land<T: 'static>(&self, path: &str, number: u64, answer: Result<T, ApiError>, more: bool) {
        let mut entries = self.entries.borrow_mut();
        let Some(entry) = entries
            .get_mut(&TypeId::of::<T>())
            .and_then(|e| e.get_mut(path))
            .filter(|e| e.running == Some(number))
        else {
            return;
        };
        if !more {
            entry.running = None;
        }
        entry.older = more && answer.is_ok();
        self.changed();
        match answer {
            Ok(data) => {
                entry.data = Some(Rc::new(data));
                entry.error = None;
            }
            Err(error) => entry.error = Some(error),
        }
    }

    fn stop<T: 'static>(&self, path: &str, number: u64) {
        let mut entries = self.entries.borrow_mut();
        if let Some(entry) = entries
            .get_mut(&TypeId::of::<T>())
            .and_then(|e| e.get_mut(path))
            .filter(|e| e.running == Some(number))
        {
            entry.running = None;
            entry.older = false;
            self.changed();
        }
    }

    /// A request of a page still runs. For benchmarks.
    pub fn is_loading(&self) -> bool {
        self.entries
            .borrow()
            .values()
            .flatten()
            .any(|(_, e)| e.running.is_some())
    }

    /// The paths of the requests that still run. For benchmarks.
    pub fn pending(&self) -> Vec<String> {
        self.entries
            .borrow()
            .values()
            .flatten()
            .filter(|(_, e)| e.running.is_some())
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// An older report is on the screen and the newer one loads.
    pub fn is_updating(&self) -> bool {
        self.entries
            .borrow()
            .values()
            .flatten()
            .any(|(_, e)| e.older)
    }

    /// Load the matching paths again when a view next asks. Shown data stays
    /// until the new answer arrives. `""` matches everything.
    pub fn refresh(&self, prefix: &str) {
        self.changed();
        for (path, entry) in self.entries.borrow_mut().values_mut().flatten() {
            if path.starts_with(prefix) {
                entry.stale = true;
            }
        }
    }

    /// Drop every answer, for the time without a window.
    pub fn forget_all(&self) {
        self.changed();
        self.entries.borrow_mut().clear();
    }

    /// Drop answers that no view used for a while. A page that did not change
    /// is not built again, so everything since the user came to it counts as used.
    pub(crate) fn forget_unused(&self, after: Duration, arrived: Instant) {
        for entries in self.entries.borrow_mut().values_mut() {
            entries.retain(|_, e| {
                e.running.is_some() || e.used.get() >= arrived || e.used.get().elapsed() < after
            });
        }
    }

    fn send<T: DeserializeOwned + Send + 'static>(
        &self,
        method: Method,
        path: String,
        body: Option<Vec<u8>>,
        done: impl FnOnce(&mut App, &mut Tx, Result<T, ApiError>) + Send + 'static,
    ) {
        let mailbox = self.mailbox.clone();
        let Link::Ready { router, runtime } = &self.link else {
            let error = ApiError {
                status: 0,
                message: "Palinex is still starting.".into(),
            };
            mailbox.send(move |app, tx| done(app, tx, Err(error)));
            return;
        };
        let router = router.clone();
        let request = async move {
            let (status, bytes) = palinex_core::inproc::call(router, method, &path, body).await;
            let answer = decode::<T>(status, &bytes);
            mailbox.send(move |app, tx| done(app, tx, answer));
        };
        if self.blocking {
            runtime.block_on(request)
        } else {
            drop(runtime.spawn(request))
        }
    }

    /// `done` runs on the UI thread. Call `app.api.refresh(..)` there for the
    /// paths that the change made old.
    pub fn post<T: DeserializeOwned + Send + 'static>(
        &self,
        path: impl Into<String>,
        body: &impl Serialize,
        done: impl FnOnce(&mut App, &mut Tx, Result<T, ApiError>) + Send + 'static,
    ) {
        let body = serde_json::to_vec(body).unwrap_or_default();
        self.send(Method::POST, path.into(), Some(body), done);
    }

    pub fn put<T: DeserializeOwned + Send + 'static>(
        &self,
        path: impl Into<String>,
        body: &impl Serialize,
        done: impl FnOnce(&mut App, &mut Tx, Result<T, ApiError>) + Send + 'static,
    ) {
        let body = serde_json::to_vec(body).unwrap_or_default();
        self.send(Method::PUT, path.into(), Some(body), done);
    }

    pub fn patch<T: DeserializeOwned + Send + 'static>(
        &self,
        path: impl Into<String>,
        body: &impl Serialize,
        done: impl FnOnce(&mut App, &mut Tx, Result<T, ApiError>) + Send + 'static,
    ) {
        let body = serde_json::to_vec(body).unwrap_or_default();
        self.send(Method::PATCH, path.into(), Some(body), done);
    }

    pub fn delete<T: DeserializeOwned + Send + 'static>(
        &self,
        path: impl Into<String>,
        done: impl FnOnce(&mut App, &mut Tx, Result<T, ApiError>) + Send + 'static,
    ) {
        self.send(Method::DELETE, path.into(), None, done);
    }

    /// One GET outside the cache, for an action such as a load of more rows.
    pub fn get<T: DeserializeOwned + Send + 'static>(
        &self,
        path: impl Into<String>,
        done: impl FnOnce(&mut App, &mut Tx, Result<T, ApiError>) + Send + 'static,
    ) {
        self.send(Method::GET, path.into(), None, done);
    }

    /// `done` runs on the UI thread after `time`.
    pub fn later(&self, time: Duration, done: impl FnOnce(&mut App, &mut Tx) + Send + 'static) {
        let mailbox = self.mailbox.clone();
        if let Link::Ready { runtime, .. } = &self.link {
            runtime.spawn(async move {
                tokio::time::sleep(time).await;
                mailbox.send(done);
            });
        } else {
            let _ = rune::task::spawn("wait", move || {
                std::thread::sleep(time);
                mailbox.send(done);
            });
        }
    }

    /// Any other work off the UI thread, for example to read or save a file.
    pub fn spawn<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut App, &mut Tx, T) + Send + 'static,
    ) {
        let mailbox = self.mailbox.clone();
        let started = rune::task::spawn("palinex", move || {
            let result = work();
            mailbox.send(move |app, tx| done(app, tx, result));
        });
        debug_assert!(started.is_ok(), "the system has a thread left");
    }
}

/// `a=1&b=x%20y` for a query string. `None` values are left out.
pub fn params(pairs: &[(&str, Option<String>)]) -> String {
    let mut out = String::new();
    for (name, value) in pairs {
        let Some(value) = value else { continue };
        if !out.is_empty() {
            out.push('&');
        }
        out.push_str(name);
        out.push('=');
        out.push_str(&encode(value));
    }
    out
}

/// Percent-encode one path segment or query value.
pub fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderMap;
    use axum::routing::get;

    use super::*;
    use crate::Prefs;

    fn app(router: Router, runtime: &tokio::runtime::Runtime) -> App {
        App::new(
            Api::connected(router, runtime.handle().clone()),
            Prefs::default(),
            None,
        )
    }

    #[test]
    fn an_older_report_shows_first_and_the_new_one_replaces_it() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let report = |uri: axum::http::Uri| async move {
            let mut headers = HeaderMap::new();
            let fresh = uri.query().unwrap_or("").contains("fresh=1");
            if !fresh {
                headers.insert("x-palinex-older", "1".parse().unwrap());
            }
            (headers, if fresh { "2" } else { "1" })
        };
        let mut app = app(Router::new().route("/api/report", get(report)), &runtime);
        let mut seen = Vec::new();
        for _ in 0..400 {
            let query = app.query::<i64>("/api/report?range=all");
            assert_eq!(app.api.is_updating(), query.data.as_deref() == Some(&1));
            if let Some(value) = query.data
                && seen.last() != Some(&(*value, query.loading))
            {
                seen.push((*value, query.loading));
            }
            if seen.last() == Some(&(2, false)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            app.poll(0.0, &mut Tx::default());
        }
        assert_eq!(seen.last(), Some(&(2, false)), "{seen:?}");
        assert!(
            seen.iter().all(|s| *s == (1, true) || *s == (2, false)),
            "{seen:?}"
        );
    }

    #[test]
    fn a_request_for_the_stored_report_never_makes_a_new_one() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        let report = move |uri: axum::http::Uri| {
            count.fetch_add(1, Ordering::Relaxed);
            async move {
                assert!(!uri.query().unwrap_or("").contains("fresh=1"));
                ([("x-palinex-older", "1")], "1")
            }
        };
        let mut app = app(Router::new().route("/api/report", get(report)), &runtime);
        let path = "/api/report?last=1";
        assert_eq!(app.api.peek::<i64>(path), None);
        for _ in 0..40 {
            app.query::<i64>(path);
            std::thread::sleep(Duration::from_millis(3));
            app.poll(0.0, &mut Tx::default());
        }
        assert!(!app.query::<i64>(path).loading);
        assert_eq!(app.api.peek::<i64>(path).as_deref(), Some(&1));
        assert_eq!(requests.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn two_screens_can_read_one_path_as_different_types() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let router = Router::new().route("/api/status", get(|| async { "7" }));
        let app = App::new(
            Api::blocking(router, runtime.handle().clone()),
            Prefs::default(),
            None,
        );
        assert_eq!(app.query::<i64>("/api/status").data.as_deref(), Some(&7));
        assert_eq!(app.query::<f64>("/api/status").data.as_deref(), Some(&7.0));
        assert_eq!(app.query::<i64>("/api/status").data.as_deref(), Some(&7));
    }
}
