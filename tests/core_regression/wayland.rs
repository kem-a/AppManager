//! The two Wayland connections sandbox-run opens itself, against a compositor of a few lines.

use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use app_manager_core::sandbox_wayland::{SandboxWaylandContext, WaylandContext, create_context};
use app_manager_core::startup_notification;
use app_manager_tests::prelude::*;
use wayland_protocols::wp::security_context::v1::server::{
    wp_security_context_manager_v1::{self, WpSecurityContextManagerV1},
    wp_security_context_v1::{self, WpSecurityContextV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, ListeningSocket, New,
    Resource,
};

mod gtk_shell {
    #[allow(clippy::single_component_path_imports)] // generated code names it
    use wayland_server;
    use wayland_server::protocol::*;

    pub mod __interfaces {
        use wayland_server::{backend as wayland_backend, protocol::__interfaces::*};
        wayland_scanner::generate_interfaces!("../data/protocols/gtk-shell.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("../data/protocols/gtk-shell.xml");
}
use gtk_shell::{gtk_shell1, gtk_shell1::GtkShell1, gtk_surface1, gtk_surface1::GtkSurface1};

/// How the compositor behaves.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Offers,
    OffersNothing,
    /// A protocol error at the commit.
    Refuses,
    /// Hangs up when the listener arrives.
    Leaves,
    /// Accepts the connection and never answers.
    Silent,
}

struct Compositor {
    mode: Mode,
    clients: usize,
    seen: Vec<String>,
    /// The socket and the pipe end it was given.
    listener: Option<(OwnedFd, OwnedFd)>,
}

impl GlobalDispatch<WpSecurityContextManagerV1, ()> for Compositor {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<WpSecurityContextManagerV1>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(new, ());
    }
}

impl Dispatch<WpSecurityContextManagerV1, ()> for Compositor {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &WpSecurityContextManagerV1,
        request: wp_security_context_manager_v1::Request,
        (): &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        use wp_security_context_manager_v1::Request;
        if let Request::CreateListener {
            id,
            listen_fd,
            close_fd,
        } = request
        {
            init.init(id, ());
            state.listener = Some((listen_fd, close_fd));
            if state.mode == Mode::Leaves {
                client.kill(
                    display,
                    wayland_server::backend::protocol::ProtocolError {
                        code: 0,
                        object_id: 1,
                        object_interface: "wl_display".into(),
                        message: "leaving".into(),
                    },
                );
            }
        }
    }
}

impl Dispatch<WpSecurityContextV1, ()> for Compositor {
    fn request(
        state: &mut Self,
        _: &Client,
        context: &WpSecurityContextV1,
        request: wp_security_context_v1::Request,
        (): &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use wp_security_context_v1::Request;
        state.seen.push(match request {
            Request::SetSandboxEngine { name } => format!("engine {name}"),
            Request::SetAppId { app_id } => format!("app {app_id}"),
            Request::SetInstanceId { instance_id } => format!("instance {instance_id}"),
            Request::Commit => {
                if state.mode == Mode::Refuses {
                    context.post_error(wp_security_context_v1::Error::InvalidMetadata, "no");
                }
                "commit".into()
            }
            _ => return,
        });
    }
}

impl GlobalDispatch<GtkShell1, ()> for Compositor {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<GtkShell1>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(new, ()).capabilities(1);
    }
}

impl Dispatch<GtkShell1, ()> for Compositor {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &GtkShell1,
        request: gtk_shell1::Request,
        (): &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let gtk_shell1::Request::SetStartupId { startup_id } = request {
            state.seen.push(startup_id.unwrap_or_default());
        }
    }
}

impl Dispatch<GtkSurface1, ()> for Compositor {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &GtkSurface1,
        _: gtk_surface1::Request,
        (): &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

fn set_display(value: Option<&str>) {
    // SAFETY: the case's other threads do not read the environment.
    match value {
        Some(value) => unsafe { std::env::set_var("WAYLAND_DISPLAY", value) },
        None => unsafe { std::env::remove_var("WAYLAND_DISPLAY") },
    }
}

fn runtime_path(name: &str) -> String {
    path!(util::getenv("XDG_RUNTIME_DIR").unwrap(), name)
}

/// Runs `body` beside a compositor on `socket` in the runtime folder.
fn with_compositor<T>(mode: Mode, socket: &str, body: impl FnOnce() -> T) -> (T, Compositor) {
    let before = open_descriptors();
    let (result, state) = run_compositor(mode, socket, body);
    let received = if state.listener.is_some() { 2 } else { 0 };
    assert_eq!(
        open_descriptors(),
        before + received,
        "a descriptor is left open"
    );
    (result, state)
}

fn run_compositor<T>(mode: Mode, socket: &str, body: impl FnOnce() -> T) -> (T, Compositor) {
    let listening = ListeningSocket::bind_absolute(runtime_path(socket).into()).unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let compositor = scope.spawn(|| {
            let mut display = Display::<Compositor>::new().unwrap();
            let mut handle = display.handle();
            if !matches!(mode, Mode::OffersNothing) {
                handle.create_global::<Compositor, WpSecurityContextManagerV1, ()>(1, ());
                handle.create_global::<Compositor, GtkShell1, ()>(1, ());
            }
            let mut state = Compositor {
                mode,
                clients: 0,
                seen: Vec::new(),
                listener: None,
            };
            let mut unanswered = Vec::new();
            // One more round after the end, for what the client sent last.
            let mut last = false;
            while !last {
                last = done.load(Ordering::SeqCst);
                while let Some(stream) = listening.accept().unwrap() {
                    state.clients += 1;
                    if mode == Mode::Silent {
                        unanswered.push(stream);
                    } else {
                        handle.insert_client(stream, Arc::new(())).unwrap();
                    }
                }
                display.dispatch_clients(&mut state).unwrap();
                display.flush_clients().unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
            state
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
        done.store(true, Ordering::SeqCst);
        let state = compositor.join().unwrap();
        match result {
            Ok(result) => (result, state),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

fn open_descriptors() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

fn hung_up(fd: &OwnedFd) -> bool {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: 0,
        revents: 0,
    };
    // SAFETY: one valid entry.
    unsafe { libc::poll(&mut poll, 1, 0) };
    poll.revents & libc::POLLHUP != 0
}

fn create(path: &str) -> (WaylandContext, std::io::PipeWriter) {
    let (reader, writer) = std::io::pipe().unwrap();
    let result = create_context(
        path,
        "org.example.Engine",
        "org.example.App",
        "instance-1",
        OwnedFd::from(reader),
    );
    (result, writer)
}

pub fn test_security_context() {
    let path = runtime_path("context");
    set_display(Some("compositor"));

    // A socket that a killed supervisor left is replaced.
    drop(UnixListener::bind(&path).unwrap());
    let ((), state) = with_compositor(Mode::Offers, "compositor", || {
        assert_eq!(create(&path).0, WaylandContext::Created);
    });
    assert_eq!(
        state.seen,
        [
            "engine org.example.Engine",
            "app org.example.App",
            "instance instance-1",
            "commit"
        ]
    );
    // The compositor holds the socket at that path, and sees the end of the launch.
    let (listener, close_fd) = state.listener.unwrap();
    let listener = UnixListener::from(listener);
    let _client = UnixStream::connect(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    listener.accept().unwrap();
    assert!(hung_up(&close_fd));
    std::fs::remove_file(&path).unwrap();

    let (writer, state) = run_compositor(Mode::Offers, "compositor", || create(&path).1);
    let (_, close_fd) = state.listener.unwrap();
    assert!(!hung_up(&close_fd), "the launch is still running");
    drop(writer);
    assert!(hung_up(&close_fd));
    std::fs::remove_file(&path).unwrap();

    // As the launcher holds it: open until it is dropped.
    let (context, state) = run_compositor(Mode::Offers, "compositor", || {
        SandboxWaylandContext::create(" org.example.App ", "launch-1").unwrap()
    });
    assert!(!context.failed);
    assert_eq!(
        state.seen[1..3],
        ["app org.example.App", "instance launch-1"]
    );
    let (_listener, close_fd) = state.listener.unwrap();
    let socket = context.socket_path.clone();
    let _client = UnixStream::connect(&socket).unwrap();
    assert!(!hung_up(&close_fd), "the launch is still running");
    drop(context);
    assert!(hung_up(&close_fd));
    assert!(!util::exists(&socket));

    // Refused by the compositor: the launcher must see that, not a missing protocol.
    expect_warning("*could not create a Wayland security context*");
    let (context, _) = with_compositor(Mode::Refuses, "compositor", || {
        SandboxWaylandContext::create("org.example.App", "launch-2").map(|context| context.failed)
    });
    assert_expected_warnings();
    assert_eq!(context, Some(true));

    // Only a compositor without the protocol, or none at all, may lead to its own socket.
    let failing = |mode| {
        let (result, _) = with_compositor(mode, "compositor", || create(&path).0);
        assert!(!util::exists(&path), "a dead socket is left");
        result
    };
    assert_eq!(failing(Mode::OffersNothing), WaylandContext::Unsupported);
    assert_eq!(failing(Mode::Refuses), WaylandContext::Failed);
    assert_eq!(failing(Mode::Leaves), WaylandContext::Failed);
    let long = runtime_path(&"x".repeat(120));
    let (result, _) = with_compositor(Mode::Offers, "compositor", || create(&long).0);
    assert_eq!(result, WaylandContext::Failed);
    set_display(Some("missing"));
    assert_eq!(create(&path).0, WaylandContext::Unsupported);

    // libwayland's default name, which SandboxWaylandContext counts on.
    set_display(None);
    let (result, _) = with_compositor(Mode::Offers, "wayland-0", || create(&path).0);
    assert_eq!(result, WaylandContext::Created);
}

pub fn test_startup_notification() {
    set_display(Some("compositor"));
    let finish = |mode, id: Option<&str>, token: Option<&str>| {
        let (time, state) = with_compositor(mode, "compositor", || {
            let start = Instant::now();
            startup_notification::complete(id, token);
            start.elapsed()
        });
        (state.seen, state.clients, time)
    };
    let seen = |id, token| finish(Mode::Offers, id, token).0;
    assert_eq!(seen(Some("id"), Some("token")), ["id", "token"]);
    assert_eq!(seen(Some("same"), Some("same")), ["same"]);
    assert_eq!(seen(Some("id"), None), ["id"]);
    assert_eq!(seen(Some(""), Some("token")), ["token"]);

    let (seen, clients, _) = finish(Mode::Offers, None, Some(""));
    assert_eq!((seen.len(), clients), (0, 0), "nothing to finish");
    let (seen, clients, _) = finish(Mode::OffersNothing, Some("id"), None);
    assert_eq!((seen.len(), clients), (0, 1));

    // It must not hold up the launcher.
    let (_, clients, time) = finish(Mode::Silent, Some("id"), None);
    assert_eq!(clients, 1);
    assert!(
        (200..1000).contains(&time.as_millis()),
        "gave up after {time:?}"
    );
    set_display(Some("missing"));
    startup_notification::complete(Some("id"), None);
}
