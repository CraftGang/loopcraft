//! The windows plugin editors show in. On Windows each editor is embedded in a window of ours,
//! owned by the app's window so that it stays in front of it. On Linux and FreeBSD a VST3 editor is embedded
//! in an X11 window of ours (under XWayland too), kept in front of the app's window when that is
//! an X11 one; elsewhere an editor shows in a window of its own when the plugin can make one.
//!
//! shortcut: CLAP editors are embedded on Windows only: on Linux and FreeBSD embedding wants the host's timer
//! and file extensions, which this host does not offer yet; a CLAP editor that can float still
//! shows.
//! On macOS a plugin that can only be embedded (in an NSView) says it has no editor here; add
//! that window when a user of macOS reports one.

use std::ffi::{CStr, c_void};

pub const API: &CStr = if cfg!(windows) {
    clap_sys::ext::gui::CLAP_WINDOW_API_WIN32
} else if cfg!(target_os = "macos") {
    clap_sys::ext::gui::CLAP_WINDOW_API_COCOA
} else {
    clap_sys::ext::gui::CLAP_WINDOW_API_X11
};

/// Whether CLAP editors are embedded in windows of ours here.
pub const EMBEDS: bool = cfg!(windows);

/// What a file a VST3 editor's run loop watches has for it ([`readable`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ready {
    /// Nothing yet.
    Nothing,
    /// Something to read.
    Data,
    /// The other end closed it, or it is no longer open: its handler is told once, then the file
    /// is no longer watched (it would stay "readable" for ever).
    Ended,
}

impl Ready {
    /// What a polled file has: its end (hung up, failed, or no longer open) before its data.
    pub fn polled(ended: bool, data: bool) -> Ready {
        if ended {
            Ready::Ended
        } else if data {
            Ready::Data
        } else {
            Ready::Nothing
        }
    }
}

/// Whether there are windows of ours to embed a VST3 editor in here.
pub const WINDOWS: bool = cfg!(any(windows, all(unix, not(target_os = "macos"))));

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AdjustWindowRectEx, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW, LoadCursorW,
        RegisterClassW, SW_HIDE, SW_SHOWNORMAL, SWP_NOMOVE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CLOSE,
        WNDCLASSW, WS_CAPTION, WS_EX_TOOLWINDOW, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_THICKFRAME,
    };

    /// The app's own window, which editor windows belong to.
    pub static OWNER: AtomicIsize = AtomicIsize::new(0);

    const CLASS: &[u16] = &[b'L' as u16, b'C' as u16, b'P' as u16, b'l' as u16, b'u' as u16, b'g' as u16, 0];

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe extern "system" fn proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if message == WM_CLOSE {
            // Hidden now and taken down on the next idle, after the plugin's editor in it.
            // SAFETY: the window's user data is its `closed` flag, alive as long as the window.
            unsafe {
                let closed = GetWindowLongPtrW(window, GWLP_USERDATA) as *const AtomicBool;
                if let Some(closed) = closed.as_ref() {
                    closed.store(true, Ordering::Release);
                }
                ShowWindow(window, SW_HIDE);
            }
            crate::wake();
            return 0;
        }
        // SAFETY: what Windows hands every window procedure.
        unsafe { DefWindowProcW(window, message, w, l) }
    }

    pub struct Window {
        hwnd: HWND,
        closed: Box<AtomicBool>,
        style: u32,
    }

    impl Window {
        pub fn open(title: &str, width: u32, height: u32, resizable: bool) -> Result<Window, String> {
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | if resizable { WS_THICKFRAME } else { 0 };
            let closed = Box::new(AtomicBool::new(false));
            // SAFETY: plain Win32 calls with arguments that outlive them; the class is registered
            // once (a second registration fails harmlessly).
            unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                let class = WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: instance,
                    lpszClassName: CLASS.as_ptr(),
                    hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                    hbrBackground: (COLOR_WINDOW + 1) as usize as HBRUSH,
                    ..std::mem::zeroed()
                };
                RegisterClassW(&class);
                let (w, h) = outer(style, width, height);
                let title = wide(title);
                let owner = OWNER.load(Ordering::Acquire) as HWND;
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    CLASS.as_ptr(),
                    title.as_ptr(),
                    style,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    w,
                    h,
                    owner,
                    std::ptr::null_mut(),
                    instance,
                    std::ptr::null(),
                );
                if hwnd.is_null() {
                    return Err("Windows would not make a window for the editor".into());
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *closed) as isize);
                Ok(Window { hwnd, closed, style })
            }
        }

        pub fn handle(&self) -> *mut c_void {
            self.hwnd
        }

        pub fn show(&self) {
            // SAFETY: our own window.
            unsafe {
                ShowWindow(self.hwnd, SW_SHOWNORMAL);
                SetForegroundWindow(self.hwnd);
            }
        }

        pub fn raise(&self) {
            self.show();
        }

        /// The editor in it is now `width` × `height`.
        pub fn resize(&mut self, width: u32, height: u32) {
            let (w, h) = outer(self.style, width, height);
            // SAFETY: our own window.
            unsafe { SetWindowPos(self.hwnd, std::ptr::null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER) };
        }

        pub fn closed(&self) -> bool {
            self.closed.load(Ordering::Acquire)
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: our own window, taken down once; its user data goes with `closed` after it.
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
        }
    }

    /// The window's size for an editor of `width` × `height` in it.
    fn outer(style: u32, width: u32, height: u32) -> (i32, i32) {
        let mut rect = RECT { left: 0, top: 0, right: width.min(16384) as i32, bottom: height.min(16384) as i32 };
        // SAFETY: a plain calculation on our own rectangle.
        unsafe { AdjustWindowRectEx(&mut rect, style, 0, WS_EX_TOOLWINDOW) };
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    /// Makes the window `handle` the size that holds an editor of `width` × `height`.
    pub fn resize_handle(handle: *mut c_void, width: u32, height: u32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongW};
        // SAFETY: a query and a resize of one of our own windows.
        unsafe {
            let style = GetWindowLongW(handle, GWL_STYLE) as u32;
            let (w, h) = outer(style, width, height);
            SetWindowPos(handle, std::ptr::null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER);
        }
    }

    /// The scale the app's window is shown at (1 at 96 DPI).
    pub fn scale() -> f64 {
        let owner = OWNER.load(Ordering::Acquire) as HWND;
        // SAFETY: a query on the app's window, or 0 for none.
        let dpi = if owner.is_null() { 0 } else { unsafe { GetDpiForWindow(owner) } };
        if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 }
    }
}

#[cfg(windows)]
pub use win32::{Window, resize_handle, scale};

/// Names the app's window, which editor windows belong to (a Win32 `HWND`, an X11 window id;
/// nothing elsewhere).
pub fn set_owner(window: *mut c_void) {
    #[cfg(windows)]
    win32::OWNER.store(window as isize, std::sync::atomic::Ordering::Release);
    #[cfg(all(unix, not(target_os = "macos")))]
    x11::OWNER.store(u32::try_from(window as usize).unwrap_or(0), std::sync::atomic::Ordering::Release);
    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    let _ = window;
}

#[cfg(all(unix, not(target_os = "macos")))]
mod x11 {
    //! One connection to the X11 display for every editor window, opened with the first. A thread
    //! of its own reads what the display sends: a window the user closed is hidden at once and
    //! taken down on the next idle, and the interface is woken for it. It also watches what VST3
    //! editors asked their run loop to watch ([`watch`], [`schedule`]) and wakes the interface
    //! only when one of those files has something to read or a timer is due, so that
    //! [`crate::idle`] runs the loop on the main thread, as VST3 asks. An editor that sits still
    //! costs the interface no frames.

    use std::error::Error;
    use std::ffi::{c_int, c_void};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{AtomEnum, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, PropMode, StackMode, WindowClass};
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    /// The app's own window, which editor windows are kept in front of (0: none, or not X11).
    pub static OWNER: AtomicU32 = AtomicU32::new(0);

    /// The files VST3 editors' run loops watch (one entry per handler).
    static WATCHED: Mutex<Vec<c_int>> = Mutex::new(Vec::new());

    /// When the next run-loop timer is due, if one is set.
    static NEXT: Mutex<Option<Instant>> = Mutex::new(None);

    /// The interface was woken for the run loop and has not idled since: no second wake for the
    /// same readable file, which stays readable until the main thread's handler reads it.
    static PENDING: AtomicBool = AtomicBool::new(false);

    /// How long the display is read for at most between two looks at the run loop's timers.
    const TICK: Duration = Duration::from_millis(15);

    /// How long a wake may go unanswered before the interface is woken again.
    const UNANSWERED: Duration = Duration::from_millis(100);

    struct Display {
        conn: RustConnection,
        root: u32,
        black: u32,
        protocols: u32,
        delete: u32,
        name: u32,
        utf8: u32,
    }

    /// The editor windows open, each with whether its size is fixed, and the ones the user closed.
    struct Windows {
        open: Vec<(u32, bool)>,
        closed: Vec<u32>,
    }

    static WINDOWS: Mutex<Windows> = Mutex::new(Windows { open: Vec::new(), closed: Vec::new() });
    static DISPLAY: OnceLock<Option<Display>> = OnceLock::new();

    fn windows() -> std::sync::MutexGuard<'static, Windows> {
        WINDOWS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn display() -> Result<&'static Display, String> {
        let display = DISPLAY.get_or_init(|| match connect() {
            Ok(display) => {
                if let Err(e) = std::thread::Builder::new().name("plugin editors".into()).spawn(read) {
                    log::warn!("plugin editor windows are not watched: {e}");
                }
                Some(display)
            }
            Err(e) => {
                log::warn!("plugin editors have no X11 display: {e}");
                None
            }
        });
        display.as_ref().ok_or_else(|| "there is no X11 display to show the editor on (is XWayland running?)".to_string())
    }

    fn connect() -> Result<Display, Box<dyn Error>> {
        // The pure-Rust connection: it is safe to share between the threads that use it.
        let (conn, screen) = RustConnection::connect(None)?;
        let (root, black) = conn.setup().roots.get(screen).map(|s| (s.root, s.black_pixel)).ok_or("the X11 display has no such screen")?;
        let atom = |name: &[u8]| -> Result<u32, Box<dyn Error>> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
        let (protocols, delete, name, utf8) = (atom(b"WM_PROTOCOLS")?, atom(b"WM_DELETE_WINDOW")?, atom(b"_NET_WM_NAME")?, atom(b"UTF8_STRING")?);
        Ok(Display { conn, root, black, protocols, delete, name, utf8 })
    }

    /// The thread that reads the display (see the module's docs).
    fn read() {
        let mut woken = Instant::now();
        loop {
            // Waits for a watched file, or a tick; not for a file already reported, while the main
            // thread has yet to read it.
            let pending = waiting(PENDING.load(Ordering::Acquire), woken.elapsed());
            let fds = if pending { Vec::new() } else { WATCHED.lock().unwrap_or_else(PoisonError::into_inner).clone() };
            let readable = wait(&fds, TICK);
            let Some(display) = DISPLAY.get().and_then(Option::as_ref) else { continue };
            let mut closed = false;
            loop {
                match display.conn.poll_for_event() {
                    Ok(Some(Event::ClientMessage(event))) if event.type_ == display.protocols && event.data.as_data32()[0] == display.delete => {
                        let _ = display.conn.unmap_window(event.window);
                        windows().closed.push(event.window);
                        closed = true;
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(e) => {
                        log::warn!("the X11 display stopped answering: {e}");
                        return;
                    }
                }
            }
            if closed {
                let _ = display.conn.flush();
            }
            let due = NEXT.lock().unwrap_or_else(PoisonError::into_inner).is_some_and(|next| next <= Instant::now());
            let run = !pending && (readable || due);
            if run {
                PENDING.store(true, Ordering::Release);
                woken = Instant::now();
            }
            if closed || run {
                crate::wake();
            }
        }
    }

    /// Whether the interface is still to answer a wake for the run loop, `since` ago: one left
    /// unanswered for too long is woken again.
    fn waiting(pending: bool, since: Duration) -> bool {
        pending && since < UNANSWERED
    }

    /// Waits up to `timeout` for one of `fds` to have something for its handler (something to
    /// read, or its end: a closed file returns at once, and its handler is to be told); whether
    /// one has.
    fn wait(fds: &[c_int], timeout: Duration) -> bool {
        poll(fds, timeout).iter().any(|p| p.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0)
    }

    /// A VST3 editor's run loop watches the file `fd`.
    pub fn watch(fd: c_int) {
        WATCHED.lock().unwrap_or_else(PoisonError::into_inner).push(fd);
    }

    /// A VST3 editor's run loop no longer watches the file `fd` (for one handler).
    pub fn unwatch(fd: c_int) {
        let mut watched = WATCHED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = watched.iter().position(|&w| w == fd) {
            watched.swap_remove(at);
        }
    }

    /// A VST3 editor set a run-loop timer next due at `at`.
    pub fn schedule(at: Instant) {
        let mut next = NEXT.lock().unwrap_or_else(PoisonError::into_inner);
        *next = Some(next.map_or(at, |n| n.min(at)));
    }

    /// The main thread ran the run loops; their next timer is due at `next`.
    pub fn idled(next: Option<Instant>) {
        *NEXT.lock().unwrap_or_else(PoisonError::into_inner) = next;
        PENDING.store(false, Ordering::Release);
    }

    /// What each of the files `fds` has now.
    pub fn readable(fds: &[c_int]) -> Vec<super::Ready> {
        let polled = poll(fds, Duration::ZERO);
        if polled.is_empty() {
            return vec![super::Ready::Nothing; fds.len()];
        }
        polled.iter().map(|p| super::Ready::polled(p.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0, p.revents & libc::POLLIN != 0)).collect()
    }

    /// Polls `fds` for something to read, waiting up to `timeout`: each with what it has, or
    /// nothing when none has anything.
    fn poll(fds: &[c_int], timeout: Duration) -> Vec<libc::pollfd> {
        let mut polled: Vec<libc::pollfd> = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        let ms = c_int::try_from(timeout.as_millis()).unwrap_or(c_int::MAX);
        // SAFETY: poll over an array of our own, its length with it.
        let ready = unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, ms) };
        if ready > 0 { polled } else { Vec::new() }
    }

    /// A size fixed at `width` × `height`, as the window manager is told it (`WM_SIZE_HINTS`:
    /// the flags for a minimum and a maximum size, then the fields in order).
    fn fix_size(display: &Display, window: u32, width: u32, height: u32) -> Result<(), Box<dyn Error>> {
        const MIN_AND_MAX: u32 = 16 | 32;
        let hints = [MIN_AND_MAX, 0, 0, 0, 0, width, height, width, height, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        display.conn.change_property32(PropMode::REPLACE, window, AtomEnum::WM_NORMAL_HINTS, AtomEnum::WM_SIZE_HINTS, &hints)?;
        Ok(())
    }

    fn side(n: u32) -> u16 {
        u16::try_from(n.max(1)).unwrap_or(u16::MAX)
    }

    pub struct Window {
        id: u32,
    }

    impl Window {
        pub fn open(title: &str, width: u32, height: u32, resizable: bool) -> Result<Window, String> {
            let display = display()?;
            let made = || -> Result<u32, Box<dyn Error>> {
                let conn = &display.conn;
                let id = conn.generate_id()?;
                let aux = CreateWindowAux::new().background_pixel(display.black);
                conn.create_window(
                    x11rb::COPY_DEPTH_FROM_PARENT,
                    id,
                    display.root,
                    0,
                    0,
                    side(width),
                    side(height),
                    0,
                    WindowClass::INPUT_OUTPUT,
                    x11rb::COPY_FROM_PARENT,
                    &aux,
                )?;
                conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_NAME, AtomEnum::STRING, title.as_bytes())?;
                conn.change_property8(PropMode::REPLACE, id, display.name, display.utf8, title.as_bytes())?;
                conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_CLASS, AtomEnum::STRING, b"loopcraft-plugin\0LoopCraft\0")?;
                conn.change_property32(PropMode::REPLACE, id, display.protocols, AtomEnum::ATOM, &[display.delete])?;
                let owner = OWNER.load(Ordering::Acquire);
                if owner != 0 {
                    conn.change_property32(PropMode::REPLACE, id, AtomEnum::WM_TRANSIENT_FOR, AtomEnum::WINDOW, &[owner])?;
                }
                if !resizable {
                    fix_size(display, id, width, height)?;
                }
                conn.flush()?;
                Ok(id)
            };
            let id = made().map_err(|e| format!("X11 would not make a window for the editor: {e}"))?;
            windows().open.push((id, !resizable));
            Ok(Window { id })
        }

        pub fn handle(&self) -> *mut c_void {
            self.id as usize as *mut c_void
        }

        pub fn show(&self) {
            let Some(display) = DISPLAY.get().and_then(Option::as_ref) else { return };
            let _ = display.conn.map_window(self.id);
            let _ = display.conn.configure_window(self.id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
            let _ = display.conn.flush();
        }

        pub fn raise(&self) {
            self.show();
        }

        /// The editor in it is now `width` × `height`.
        pub fn resize(&mut self, width: u32, height: u32) {
            resize_handle(self.handle(), width, height);
        }

        pub fn closed(&self) -> bool {
            windows().closed.contains(&self.id)
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            let mut windows = windows();
            windows.open.retain(|(id, _)| *id != self.id);
            windows.closed.retain(|id| *id != self.id);
            drop(windows);
            if let Some(display) = DISPLAY.get().and_then(Option::as_ref) {
                let _ = display.conn.destroy_window(self.id);
                let _ = display.conn.flush();
            }
        }
    }

    /// Makes the window `handle` the size that holds an editor of `width` × `height`.
    pub fn resize_handle(handle: *mut c_void, width: u32, height: u32) {
        let Some(display) = DISPLAY.get().and_then(Option::as_ref) else { return };
        let Ok(id) = u32::try_from(handle as usize) else { return };
        if windows().open.iter().any(|(open, fixed)| *open == id && *fixed) {
            let _ = fix_size(display, id, width, height);
        }
        let _ = display.conn.configure_window(id, &ConfigureWindowAux::new().width(u32::from(side(width))).height(u32::from(side(height))));
        let _ = display.conn.flush();
    }

    /// The scale editors are shown at: theirs to choose on X11.
    pub fn scale() -> f64 {
        1.0
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_file_wakes_only_once_it_has_something_to_read() {
            let mut fds = [0 as c_int; 2];
            // SAFETY: a pipe of our own, closed below.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            let [read, write] = fds;
            assert!(!wait(&[read], Duration::ZERO), "an empty pipe has nothing to read");
            assert!(!wait(&[], Duration::ZERO), "nothing watched, nothing to read");
            // SAFETY: one byte from a live buffer into our pipe.
            assert_eq!(unsafe { libc::write(write, [1u8].as_ptr().cast(), 1) }, 1);
            assert!(wait(&[read], Duration::ZERO));
            assert!(wait(&[read], Duration::from_secs(1)), "a readable file does not wait the timeout");
            assert_eq!(readable(&[read]), vec![super::super::Ready::Data]);
            // SAFETY: our own pipe's writing end, closed once.
            unsafe { libc::close(write) };
            assert_eq!(readable(&[read]), vec![super::super::Ready::Ended], "the other end closed it");
            // SAFETY: our own pipe's reading end, closed once.
            unsafe { libc::close(read) };
        }

        #[test]
        fn a_file_closed_while_watched_ends_rather_than_spinning() {
            let mut fds = [0 as c_int; 2];
            // SAFETY: a pipe of our own, closed at once.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            // SAFETY: our own pipe, closed once.
            unsafe {
                libc::close(fds[0]);
                libc::close(fds[1]);
            }
            // poll answers at once for a file that is not open: that is its end, for its handler.
            assert!(wait(&[fds[0]], Duration::from_secs(5)));
            assert_eq!(readable(&[fds[0]]), vec![super::super::Ready::Ended]);
        }

        #[test]
        fn a_wake_left_unanswered_is_given_again() {
            assert!(!waiting(false, Duration::ZERO));
            assert!(waiting(true, Duration::ZERO), "no second wake while the first is answered");
            assert!(!waiting(true, UNANSWERED), "but a wake nobody answered is given again");
        }

        #[test]
        fn handlers_watching_the_same_file_let_go_of_it_one_at_a_time() {
            // A descriptor no other test watches.
            let fd = c_int::MAX - 7;
            let count = || WATCHED.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|&&w| w == fd).count();
            watch(fd);
            watch(fd);
            assert_eq!(count(), 2);
            unwatch(fd);
            assert_eq!(count(), 1);
            unwatch(fd);
            unwatch(fd);
            assert_eq!(count(), 0);
        }

        #[test]
        fn the_earliest_timer_is_the_one_waited_for_until_the_next_idle() {
            let now = Instant::now();
            schedule(now + Duration::from_secs(9));
            schedule(now + Duration::from_secs(3));
            schedule(now + Duration::from_secs(5));
            assert_eq!(*NEXT.lock().unwrap_or_else(PoisonError::into_inner), Some(now + Duration::from_secs(3)));
            PENDING.store(true, Ordering::Release);
            idled(None);
            assert_eq!(*NEXT.lock().unwrap_or_else(PoisonError::into_inner), None);
            assert!(!PENDING.load(Ordering::Acquire));
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub use x11::{Window, idled, readable, resize_handle, scale, schedule, unwatch, watch};

#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
pub struct Window;

#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
impl Window {
    pub fn open(_title: &str, _width: u32, _height: u32, _resizable: bool) -> Result<Window, String> {
        Err("plugin editors are shown in windows of their own on this system".into())
    }
    pub fn handle(&self) -> *mut c_void {
        std::ptr::null_mut()
    }
    pub fn show(&self) {}
    pub fn raise(&self) {}
    pub fn resize(&mut self, _width: u32, _height: u32) {}
    pub fn closed(&self) -> bool {
        true
    }
}

#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
pub fn resize_handle(_handle: *mut c_void, _width: u32, _height: u32) {}

#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
pub fn scale() -> f64 {
    1.0
}

/// Linux's VST3 run loop, where there is none: nothing is ever watched or scheduled.
#[cfg(not(all(unix, not(target_os = "macos"))))]
pub fn watch(_fd: std::ffi::c_int) {}

#[cfg(not(all(unix, not(target_os = "macos"))))]
pub fn unwatch(_fd: std::ffi::c_int) {}

#[cfg(not(all(unix, not(target_os = "macos"))))]
pub fn schedule(_at: std::time::Instant) {}

#[cfg(not(all(unix, not(target_os = "macos"))))]
pub fn idled(_next: Option<std::time::Instant>) {}

#[cfg(not(all(unix, not(target_os = "macos"))))]
pub fn readable(fds: &[std::ffi::c_int]) -> Vec<Ready> {
    fds.iter().map(|_| Ready::polled(false, false)).collect()
}
