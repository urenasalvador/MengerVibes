// SPDX-License-Identifier: GPL-3.0-only

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

use crate::math_graph::Project;

use super::Request;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ViewportMode {
    Navigation,
    Refine,
}

pub struct ViewportRequest {
    pub project: Arc<Project>,
    pub image: Request,
    pub projection: [f32; 4],
    pub mode: ViewportMode,
}

impl ViewportRequest {
    fn matches(&self, other: &Self) -> bool {
        self.image.samples == other.image.samples && self.matches_except_samples(other)
    }

    /// The same view and scene; only the sample target may differ.
    fn matches_except_samples(&self, other: &Self) -> bool {
        self.mode == other.mode
            && self.projection == other.projection
            && self.image.width == other.image.width
            && self.image.height == other.image.height
            && self.image.time_limit == other.image.time_limit
            && self.image.uniforms == other.image.uniforms
            && self.image.environment == other.image.environment
            && (Arc::ptr_eq(&self.project, &other.project)
                || self.project.has_same_render_graph(&other.project))
    }
}

pub struct ViewportFrame {
    pub completed_samples: u32,
    pub latest_bucket: Option<[u32; 4]>,
    pub image: image::RgbaImage,
}

#[derive(Clone, Copy)]
pub struct ViewportProgress {
    pub mode: ViewportMode,
    pub fraction: f32,
}

pub enum ViewportEvent {
    Frame(ViewportFrame),
    Progress(ViewportProgress),
}

/// Shared by the viewport session and a refining worker: the sample target can change while
/// the worker runs, and a finished refinement leaves its accumulated image here so a higher
/// target continues it instead of starting again.
pub struct Continuation {
    target: AtomicU32,
    saved: Mutex<Option<(u32, Box<dyn std::any::Any + Send>)>>,
}

impl Continuation {
    pub fn new(target: u32) -> Self {
        Self { target: AtomicU32::new(target.max(1)), saved: Mutex::new(None) }
    }

    /// The current sample target.
    pub fn target(&self) -> u32 {
        self.target.load(Ordering::Relaxed).max(1)
    }

    fn set_target(&self, target: u32) {
        self.target.store(target.max(1), Ordering::Relaxed);
    }

    /// Samples in the saved accumulation, if a refinement finished.
    pub fn completed(&self) -> Option<u32> {
        self.saved.lock().unwrap().as_ref().map(|(completed, _)| *completed)
    }

    /// Takes the saved accumulation and its sample count, to continue it.
    pub fn take(&self) -> Option<(u32, Box<dyn std::any::Any + Send>)> {
        self.saved.lock().unwrap().take()
    }

    pub fn save(&self, completed: u32, accumulation: Box<dyn std::any::Any + Send>) {
        *self.saved.lock().unwrap() = Some((completed, accumulation));
    }
}

/// An image-producing viewport backend. GPU backends can keep their frames on
/// the device and encode directly into the presentation target instead.
pub trait ViewportRenderer {
    fn render_viewport(
        &self,
        request: &ViewportRequest,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(ViewportEvent),
    ) -> Result<(), String>;

    /// `render_viewport` for a session that can change the sample target or continue a finished
    /// refinement. A backend that cannot just renders the request.
    fn render_viewport_continuing(
        &self,
        request: &ViewportRequest,
        cancel: &AtomicBool,
        _continuation: &Continuation,
        emit: &mut dyn FnMut(ViewportEvent),
    ) -> Result<(), String> {
        self.render_viewport(request, cancel, emit)
    }
}

#[derive(Default)]
struct Updates {
    frame: Option<ViewportFrame>,
    progress: Option<ViewportProgress>,
    /// Time the worker needed to produce `frame`, without waiting for the UI to pick it up.
    rendered: Option<Duration>,
    /// When the worker started `frame`.
    began: Option<Instant>,
}

/// A renderer and request handed to the worker thread.
type Slot<R> = Arc<Mutex<Option<(R, Arc<ViewportRequest>)>>>;

struct Job<R> {
    started: Instant,
    renderer: R,
    request: Arc<ViewportRequest>,
    cancel: Arc<AtomicBool>,
    updates: Arc<Mutex<Updates>>,
    result: Receiver<Result<(), String>>,
    /// Newest navigation request; the worker renders it as soon as its current frame is done.
    next: Slot<R>,
    /// The last renderer and request the worker finished.
    last: Slot<R>,
    continuation: Arc<Continuation>,
}

impl<R> Drop for Job<R> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub struct ViewportSession<R> {
    pub last_navigation_latency: Option<Duration>,
    /// How long the worker took to render the last navigation frame, measured in the worker
    /// (the latency above also includes waiting for the next UI frame).
    pub last_navigation_render: Option<Duration>,
    pub last_frame_mode: Option<ViewportMode>,
    job: Option<Job<R>>,
    finished: Option<(R, Arc<ViewportRequest>, Arc<Continuation>)>,
    pub progress: Option<ViewportProgress>,
    pub error: Option<String>,
}

impl<R> Default for ViewportSession<R> {
    fn default() -> Self {
        Self {
            last_navigation_latency: None,
            last_navigation_render: None,
            last_frame_mode: None,
            job: None,
            finished: None,
            progress: None,
            error: None,
        }
    }
}

impl<R: ViewportRenderer + Clone + PartialEq + Send + 'static> ViewportSession<R> {
    pub fn update(
        &mut self,
        renderer: R,
        request: ViewportRequest,
        wake: impl Fn() + Send + 'static,
    ) {
        if let Some(job) = &mut self.job {
            // A new sample target for the same view: the running refinement adopts it.
            if job.request.mode == ViewportMode::Refine
                && request.mode == ViewportMode::Refine
                && job.renderer == renderer
                && !job.cancel.load(Ordering::Relaxed)
                && job.request.matches_except_samples(&request)
            {
                if job.request.image.samples != request.image.samples {
                    job.continuation.set_target(request.image.samples);
                    job.request = Arc::new(request);
                }
                return;
            }
            if job.request.mode == ViewportMode::Navigation
                && request.mode == ViewportMode::Navigation
                && !job.cancel.load(Ordering::Relaxed)
            {
                // The worker starts on this as soon as it finishes its current frame, so
                // moving frames follow the camera without waiting for the UI to restart it.
                *job.next.lock().unwrap() = Some((renderer, Arc::new(request)));
                return;
            }
            // A navigation frame can finish while the camera continues moving.
            if job.renderer != renderer || job.request.mode != request.mode
                || (job.request.mode == ViewportMode::Refine && !job.request.matches(&request))
            {
                job.cancel.store(true, Ordering::Relaxed);
            }
            return;
        }
        let mut resume = None;
        if let Some((last, previous, continuation)) = &self.finished
            && *last == renderer
        {
            if previous.matches(&request) {
                return;
            }
            // The same view with another sample target: a finished refinement with at least
            // that many samples stays; a higher target continues from its accumulation.
            if previous.mode == ViewportMode::Refine
                && request.mode == ViewportMode::Refine
                && previous.matches_except_samples(&request)
                && let Some(completed) = continuation.completed()
            {
                if request.image.samples <= completed {
                    return;
                }
                continuation.set_target(request.image.samples);
                resume = Some(continuation.clone());
            }
        }
        // The next job can replace the displayed image before it finishes.
        self.finished = None;
        let continuation = resume.unwrap_or_else(|| Arc::new(Continuation::new(request.image.samples)));
        let request = Arc::new(request);
        let cancel = Arc::new(AtomicBool::new(false));
        let updates = Arc::new(Mutex::new(Updates::default()));
        let (sender, result) = mpsc::channel();
        let started = Instant::now();
        let next: Slot<R> = Arc::new(Mutex::new(None));
        let last: Slot<R> = Arc::new(Mutex::new(None));
        let (work, abort, mailbox, backend, pending, finished, shared) = (
            request.clone(),
            cancel.clone(),
            updates.clone(),
            renderer.clone(),
            next.clone(),
            last.clone(),
            continuation.clone(),
        );
        std::thread::spawn(move || {
            let mut last_progress_wake = Instant::now();
            let (mut backend, mut work) = (backend, work);
            let result = loop {
                let frame_started = Instant::now();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    backend.render_viewport_continuing(&work, &abort, &shared, &mut |event| match event {
                        ViewportEvent::Frame(frame) => {
                            let mut updates = mailbox.lock().unwrap();
                            // An overlay needs the latest complete image underneath it.
                            if frame.latest_bucket.is_some()
                                && updates.frame.as_ref().is_some_and(|image| image.latest_bucket.is_none())
                            {
                                return;
                            }
                            updates.frame = Some(frame);
                            updates.rendered = Some(frame_started.elapsed());
                            updates.began = Some(frame_started);
                            drop(updates);
                            wake();
                        }
                        ViewportEvent::Progress(progress) => {
                            mailbox.lock().unwrap().progress = Some(progress);
                            if last_progress_wake.elapsed() >= Duration::from_millis(50) {
                                last_progress_wake = Instant::now();
                                wake();
                            }
                        }
                    })
                }))
                .unwrap_or_else(|_| Err("Viewport worker stopped".into()));
                if result.is_ok() {
                    *finished.lock().unwrap() = Some((backend.clone(), work.clone()));
                    if work.mode == ViewportMode::Navigation
                        && !abort.load(Ordering::Relaxed)
                        && let Some((next_backend, next_work)) = pending.lock().unwrap().take()
                    {
                        (backend, work) = (next_backend, next_work);
                        continue;
                    }
                }
                break result;
            };
            let _ = sender.send(result);
            wake();
        });
        self.progress = Some(ViewportProgress {
            mode: ViewportMode::Navigation,
            fraction: 0.0,
        });
        self.error = None;
        self.job = Some(Job {
            started,
            renderer,
            request,
            cancel,
            updates,
            result,
            next,
            last,
            continuation,
        });
    }

    pub fn poll(&mut self) -> Option<ViewportFrame> {
        self.last_navigation_latency = None;
        self.last_navigation_render = None;
        self.last_frame_mode = None;
        let job = self.job.as_ref()?;
        let result = job.result.try_recv();
        let mut frame = None;
        if !job.cancel.load(Ordering::Relaxed) {
            let mut updates = job.updates.lock().unwrap();
            frame = updates.frame.take();
            if frame.is_some() {
                self.last_frame_mode = Some(job.request.mode);
            }
            if frame.is_some() && job.request.mode == ViewportMode::Navigation {
                self.last_navigation_latency =
                    Some(updates.began.take().unwrap_or(job.started).elapsed());
                self.last_navigation_render = updates.rendered.take();
            }
            if let Some(progress) = updates.progress {
                self.progress = Some(progress);
            }
            match result {
                Ok(outcome) => self.error = outcome.err(),
                Err(TryRecvError::Disconnected) => {
                    self.error = Some("Viewport worker stopped".into())
                }
                Err(TryRecvError::Empty) => return frame,
            }
            let (renderer, request) = job.last
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| (job.renderer.clone(), job.request.clone()));
            self.finished = Some((renderer, request, job.continuation.clone()));
        } else if matches!(result, Err(TryRecvError::Empty)) {
            return None;
        }
        self.job = None;
        frame
    }

    pub fn clear(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.finished = None;
        self.progress = None;
        self.error = None;
    }
}

#[cfg(test)]
#[test]
fn changing_the_view_discards_the_cancelled_refinement() {
    #[derive(Clone, Copy, PartialEq)]
    struct Backend;

    impl ViewportRenderer for Backend {
        fn render_viewport(
            &self,
            request: &ViewportRequest,
            cancel: &AtomicBool,
            emit: &mut dyn FnMut(ViewportEvent),
        ) -> Result<(), String> {
            if request.image.width == 1 {
                let deadline = Instant::now() + Duration::from_secs(3);
                while !cancel.load(Ordering::Relaxed) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(cancel.load(Ordering::Relaxed));
            }
            // A backend can finish encoding a frame while cancellation arrives.
            emit(ViewportEvent::Frame(ViewportFrame {
                completed_samples: 1,
                latest_bucket: None,
                image: image::RgbaImage::new(request.image.width, 1),
            }));
            Ok(())
        }
    }

    let project = Arc::new(Project::new("Viewport cancellation"));
    let request = |width| ViewportRequest {
        project: project.clone(),
        image: Request {
            width,
            height: 1,
            samples: 1,
            time_limit: Duration::ZERO,
            uniforms: [0.0; super::camera::CAMERA_UNIFORM_FLOATS],
            environment: None,
        },
        projection: [0.0, 0.0, 1.0, 0.0],
        mode: ViewportMode::Refine,
    };
    let mut session = ViewportSession::default();
    let (send, receive) = mpsc::channel();
    session.update(Backend, request(1), move || {
        let _ = send.send(());
    });
    session.update(Backend, request(2), || {});
    for _ in 0..2 {
        receive.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(session.poll().is_none());
    }
    let (send, receive) = mpsc::channel();
    session.update(Backend, request(2), move || {
        let _ = send.send(());
    });
    receive.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(session.poll().unwrap().image.width(), 2);
    receive.recv_timeout(Duration::from_secs(5)).unwrap();
    session.poll();

    let (send, receive) = mpsc::channel();
    session.update(Backend, request(1), move || { let _ = send.send(()); });
    session.update(Backend, request(2), || {});
    for _ in 0..2 {
        receive.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(session.poll().is_none());
    }
    let (send, receive) = mpsc::channel();
    session.update(Backend, request(2), move || { let _ = send.send(()); });
    receive.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(session.poll().unwrap().image.width(), 2);
}

#[cfg(test)]
#[test]
fn navigation_worker_renders_the_newest_request_without_waiting_for_the_ui() {
    #[derive(Clone)]
    struct Backend(Arc<Mutex<Vec<u32>>>);

    impl PartialEq for Backend {
        fn eq(&self, other: &Self) -> bool {
            Arc::ptr_eq(&self.0, &other.0)
        }
    }

    impl ViewportRenderer for Backend {
        fn render_viewport(
            &self,
            request: &ViewportRequest,
            _cancel: &AtomicBool,
            emit: &mut dyn FnMut(ViewportEvent),
        ) -> Result<(), String> {
            std::thread::sleep(Duration::from_millis(60));
            self.0.lock().unwrap().push(request.image.width);
            emit(ViewportEvent::Frame(ViewportFrame {
                completed_samples: 0,
                latest_bucket: None,
                image: image::RgbaImage::new(request.image.width, 1),
            }));
            Ok(())
        }
    }

    let project = Arc::new(Project::new("Navigation queue"));
    let request = |width| ViewportRequest {
        project: project.clone(),
        image: Request {
            width,
            height: 1,
            samples: 1,
            time_limit: Duration::ZERO,
            uniforms: [0.0; super::camera::CAMERA_UNIFORM_FLOATS],
            environment: None,
        },
        projection: [0.0, 0.0, 1.0, 0.0],
        mode: ViewportMode::Navigation,
    };
    let rendered = Arc::new(Mutex::new(Vec::new()));
    let backend = Backend(rendered.clone());
    let mut session = ViewportSession::default();
    session.update(backend.clone(), request(1), || {});
    std::thread::sleep(Duration::from_millis(10));
    // The second request is replaced by the third before the worker gets to it.
    session.update(backend.clone(), request(2), || {});
    session.update(backend.clone(), request(3), || {});
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut shown = 0;
    while Instant::now() < deadline && shown != 3 {
        if let Some(frame) = session.poll() {
            shown = frame.image.width();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(shown, 3);
    assert_eq!(*rendered.lock().unwrap(), [1, 3]);
}
