//! Printing on macOS: the page in an offscreen `WKWebView`, printed by its
//! own print operation (`-[WKWebView printOperationWithPrintInfo:]`, macOS
//! 11), as a sheet on the window.
//!
//! The web view runs no script (`javaScriptEnabled` and
//! `allowsContentJavaScript` off), keeps nothing (a non-persistent data
//! store), draws in the light appearance whatever the system's, and loads
//! the page with no base URL, so it reaches no file; the page's own policy
//! refuses every load besides. It lives in a [`PrintDelegate`], the web
//! view's navigation delegate and the print operation's, which [`JOBS`]
//! keeps until the operation has run: a Cancel drops it as a Print does.
//!
//! `NSPrintOperation` doesn't retain its delegate, so once the sheet is up
//! nothing lets the delegate go but `printOperationDidRun:`. A failure the
//! web view reports after that (its renderer stopping, a failed navigation)
//! is kept and told when the panel closes. A window closed while the page
//! loads gets no sheet: the print ends quietly.
//!
//! Each step is AppKit's asynchronous work on the main run loop (the load,
//! then the sheet), so nothing here blocks the UI. A load that never ends
//! fails after [`LOAD_TIMEOUT`].

use std::cell::{Cell, RefCell};
use std::ffi::c_void;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject};
use objc2::{define_class, msg_send, sel, AllocAnyThread, DefinedClass};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSURL};

use super::{Ended, PrintJob};

#[link(name = "WebKit", kind = "framework")]
unsafe extern "C" {}

/// How long the page may take to load before the print gives up.
const LOAD_TIMEOUT: f64 = 20.0;
/// A moment after the load for the page's pictures to decode.
const SETTLE: f64 = 0.1;
/// The page's margins, in points, on every side (the print panel can change
/// them).
const MARGIN: f64 = 36.0;

/// `NSPrintingPaginationModeAutomatic` / `Fit`.
const PAGINATION_AUTOMATIC: usize = 0;
const PAGINATION_FIT: usize = 1;
/// The print panel's options: copies, page range, paper size, orientation,
/// scale and the preview.
const PANEL_OPTIONS: usize = 1 | 2 | 4 | 8 | 16 | (1 << 17);

/// Called once, on the main thread, with how the print ended.
pub type Done = Box<dyn FnOnce(Ended)>;

thread_local! {
    /// The prints under way: each delegate (and so its web view) lives here
    /// until its operation has run.
    static JOBS: RefCell<Vec<Retained<PrintDelegate>>> = const { RefCell::new(Vec::new()) };
}

pub struct Ivars {
    web_view: RefCell<Option<Retained<AnyObject>>>,
    /// The window the sheet goes on.
    window: RefCell<Option<Retained<AnyObject>>>,
    title: String,
    done: RefCell<Option<Done>>,
    /// The page is laid out and the print is starting.
    started: Cell<bool>,
    /// The sheet is up: the operation holds this delegate (unretained)
    /// until `printOperationDidRun:`.
    running: Cell<bool>,
    /// A failure that came while the sheet was up, told once it closes.
    failed: RefCell<Option<String>>,
}

define_class!(
    /// One print: the web view's navigation delegate, then the print
    /// operation's.
    #[unsafe(super(NSObject))]
    #[name = "ShelbiPrintDelegate"]
    #[ivars = Ivars]
    pub struct PrintDelegate;

    impl PrintDelegate {
        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _web_view: *mut AnyObject, _navigation: *mut AnyObject) {
            tracing::debug!("print: the page is laid out");
            // SAFETY: performSelector on ourselves, a method below.
            unsafe {
                let _: () = msg_send![self, performSelector: sel!(shelbiStartPrint), withObject: std::ptr::null::<AnyObject>(), afterDelay: SETTLE];
            }
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(&self, _web_view: *mut AnyObject, _navigation: *mut AnyObject, error: *mut AnyObject) {
            self.fail(format!("The page couldn\u{2019}t be laid out: {}", describe(error)));
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional(&self, _web_view: *mut AnyObject, _navigation: *mut AnyObject, error: *mut AnyObject) {
            self.fail(format!("The page couldn\u{2019}t be laid out: {}", describe(error)));
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn did_terminate(&self, _web_view: *mut AnyObject) {
            self.fail("The page\u{2019}s renderer stopped".into());
        }

        #[unsafe(method(shelbiTimeout))]
        fn timeout(&self) {
            if !self.ivars().started.get() {
                self.finish(Err("The page took too long to lay out".into()));
            }
        }

        #[unsafe(method(shelbiStartPrint))]
        fn start_print(&self) {
            if self.ivars().started.replace(true) {
                return;
            }
            tracing::debug!("print: starting the print operation");
            if let Err(why) = self.run_operation() {
                self.finish(Err(why));
            }
        }

        #[unsafe(method(printOperationDidRun:success:contextInfo:))]
        fn did_run(&self, _operation: *mut AnyObject, success: Bool, _context: *mut c_void) {
            self.ivars().running.set(false);
            let failed = self.ivars().failed.borrow_mut().take();
            self.finish(failed.map_or(Ok(success.as_bool()), Err));
        }
    }
);

impl PrintDelegate {
    fn new(ivars: Ivars) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ivars);
        // SAFETY: NSObject's init on a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }

    /// The web view failed. Before the sheet is up the print ends here;
    /// after, the operation still holds this delegate, so the failure waits
    /// for `printOperationDidRun:`.
    fn fail(&self, why: String) {
        if self.ivars().running.get() {
            tracing::warn!(error = %why, "print: the page failed under the print panel");
            self.ivars().failed.borrow_mut().get_or_insert(why);
            return;
        }
        self.finish(Err(why));
    }

    /// Report how the print ended (once), and let the web view and this
    /// delegate go. Never while the sheet is up ([`Self::fail`]).
    fn finish(&self, result: Ended) {
        if self.ivars().running.get() {
            return;
        }
        let done = self.ivars().done.borrow_mut().take();
        let Some(done) = done else {
            return;
        };
        if let Some(web_view) = self.ivars().web_view.borrow_mut().take() {
            // SAFETY: the web view we made; a nil delegate is allowed.
            unsafe {
                let _: () = msg_send![&*web_view, setNavigationDelegate: std::ptr::null::<AnyObject>()];
            }
        }
        self.ivars().window.borrow_mut().take();
        done(result);
        // Let this delegate go once AppKit is done calling it (the end of
        // this turn of the run loop), not in the middle of its own method.
        let me = self as *const Self;
        let taken = JOBS.with(|jobs| {
            let mut jobs = jobs.borrow_mut();
            let at = jobs.iter().position(|j| std::ptr::eq(&**j, me))?;
            Some(jobs.swap_remove(at))
        });
        if let Some(taken) = taken {
            let _ = Retained::autorelease_ptr(taken);
        }
    }

    /// Start the print operation over the loaded page: the panel as a sheet
    /// on the window.
    fn run_operation(&self) -> Result<(), String> {
        let ivars = self.ivars();
        let web_view = ivars.web_view.borrow().clone().ok_or("The page went away")?;
        let window = ivars.window.borrow().clone().ok_or("The window went away")?;
        if !window_is_open(&window) {
            // Closed while the page loaded: no sheet on it, and nothing to
            // say (no window is left to say it in).
            tracing::debug!("print: the window closed before the print panel");
            self.finish(Ok(false));
            return Ok(());
        }
        // SAFETY: AppKit's documented print API on objects we hold; every
        // class exists on macOS 11 and later, and `printOperationWithPrintInfo:`
        // is checked before it's sent.
        unsafe {
            let responds: bool = msg_send![&*web_view, respondsToSelector: sel!(printOperationWithPrintInfo:)];
            if !responds {
                return Err("Printing needs macOS 11 or later".into());
            }
            let class = AnyClass::get(c"NSPrintInfo").ok_or("AppKit has no NSPrintInfo")?;
            let shared: *mut AnyObject = msg_send![class, sharedPrintInfo];
            let info: Retained<AnyObject> = msg_send![shared, copy];
            let _: () = msg_send![&*info, setHorizontalPagination: PAGINATION_FIT];
            let _: () = msg_send![&*info, setVerticalPagination: PAGINATION_AUTOMATIC];
            let _: () = msg_send![&*info, setHorizontallyCentered: false];
            let _: () = msg_send![&*info, setVerticallyCentered: false];
            let _: () = msg_send![&*info, setTopMargin: MARGIN];
            let _: () = msg_send![&*info, setBottomMargin: MARGIN];
            let _: () = msg_send![&*info, setLeftMargin: MARGIN];
            let _: () = msg_send![&*info, setRightMargin: MARGIN];
            let operation: Retained<AnyObject> = msg_send![&*web_view, printOperationWithPrintInfo: &*info];
            let _: () = msg_send![&*operation, setShowsPrintPanel: true];
            let _: () = msg_send![&*operation, setShowsProgressPanel: true];
            let title = NSString::from_str(&ivars.title);
            let _: () = msg_send![&*operation, setJobTitle: &*title];
            let panel: *mut AnyObject = msg_send![&*operation, printPanel];
            if !panel.is_null() {
                let _: () = msg_send![panel, setOptions: PANEL_OPTIONS];
            }
            // A print operation over a web view with no frame prints blank
            // pages: give its view the paper's size.
            let paper: NSSize = msg_send![&*info, paperSize];
            let view: *mut AnyObject = msg_send![&*operation, view];
            if !view.is_null() {
                let frame = NSRect::new(NSPoint::new(0.0, 0.0), paper);
                let _: () = msg_send![view, setFrame: frame];
            }
            // From here the operation holds this delegate, unretained, until
            // it has run: nothing else may let it go.
            ivars.running.set(true);
            let _: () = msg_send![
                &*operation,
                runOperationModalForWindow: &*window,
                delegate: self,
                didRunSelector: sel!(printOperationDidRun:success:contextInfo:),
                contextInfo: std::ptr::null_mut::<c_void>()
            ];
        }
        Ok(())
    }
}

/// Whether `window` is still open: on screen, or in the Dock. A closed
/// window is neither (it stays alive only while we hold it). While the app
/// is hidden (⌘H) no window is visible, so one is taken as open then.
fn window_is_open(window: &AnyObject) -> bool {
    // SAFETY: `isVisible` and `isMiniaturized` are NSWindow properties,
    // `isHidden` NSApplication's, on the shared application.
    unsafe {
        let visible: bool = msg_send![window, isVisible];
        let miniaturized: bool = msg_send![window, isMiniaturized];
        let app_hidden = AnyClass::get(c"NSApplication").is_some_and(|class| {
            let app: *mut AnyObject = msg_send![class, sharedApplication];
            !app.is_null() && msg_send![app, isHidden]
        });
        visible || miniaturized || app_hidden
    }
}

/// An `NSError`'s description.
fn describe(error: *mut AnyObject) -> String {
    if error.is_null() {
        return "unknown error".into();
    }
    // SAFETY: WebKit passes an NSError; `localizedDescription` is an NSString.
    unsafe {
        let text: *mut NSString = msg_send![error, localizedDescription];
        text.as_ref().map_or_else(|| "unknown error".into(), |t| t.to_string())
    }
}

/// Load `job`'s page offscreen and, once it's laid out, open the print
/// panel as a sheet on the `NSWindow` at `ns_window`. `done` hears how it
/// ended, after the panel closes. Main thread only.
pub fn start(job: PrintJob, ns_window: usize, done: Done) -> Result<(), String> {
    // SAFETY: WebKit's and AppKit's documented API, on the main thread (the
    // caller's, gpui's), with every class looked up before use.
    unsafe {
        let class = |name: &std::ffi::CStr| AnyClass::get(name).ok_or_else(|| format!("WebKit has no {name:?}"));
        let window = Retained::retain(ns_window as *mut AnyObject).ok_or("The window went away")?;
        let config: Retained<AnyObject> = msg_send![class(c"WKWebViewConfiguration")?, new];
        let prefs: *mut AnyObject = msg_send![&*config, preferences];
        if !prefs.is_null() {
            let _: () = msg_send![prefs, setJavaScriptEnabled: false];
        }
        let page_prefs: *mut AnyObject = msg_send![&*config, defaultWebpagePreferences];
        if !page_prefs.is_null() {
            let responds: bool = msg_send![page_prefs, respondsToSelector: sel!(setAllowsContentJavaScript:)];
            if responds {
                let _: () = msg_send![page_prefs, setAllowsContentJavaScript: false];
            }
        }
        let store: *mut AnyObject = msg_send![class(c"WKWebsiteDataStore")?, nonPersistentDataStore];
        if !store.is_null() {
            let _: () = msg_send![&*config, setWebsiteDataStore: store];
        }
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(612.0, 792.0));
        let alloc: Allocated<AnyObject> = msg_send![class(c"WKWebView")?, alloc];
        let web_view: Option<Retained<AnyObject>> = msg_send![alloc, initWithFrame: frame, configuration: &*config];
        let web_view = web_view.ok_or("WebKit couldn\u{2019}t make a web view")?;
        if let Some(appearance) = AnyClass::get(c"NSAppearance") {
            let name = NSString::from_str("NSAppearanceNameAqua");
            let aqua: *mut AnyObject = msg_send![appearance, appearanceNamed: &*name];
            if !aqua.is_null() {
                let _: () = msg_send![&*web_view, setAppearance: aqua];
            }
        }
        let delegate = PrintDelegate::new(Ivars {
            web_view: RefCell::new(Some(web_view.clone())),
            window: RefCell::new(Some(window)),
            title: job.title.clone(),
            done: RefCell::new(Some(done)),
            started: Cell::new(false),
            running: Cell::new(false),
            failed: RefCell::new(None),
        });
        JOBS.with(|jobs| jobs.borrow_mut().push(delegate.clone()));
        let _: () = msg_send![&*web_view, setNavigationDelegate: &*delegate];
        let html = NSString::from_str(&job.html);
        let _: *mut AnyObject = msg_send![&*web_view, loadHTMLString: &*html, baseURL: std::ptr::null::<NSURL>()];
        let _: () = msg_send![&*delegate, performSelector: sel!(shelbiTimeout), withObject: std::ptr::null::<AnyObject>(), afterDelay: LOAD_TIMEOUT];
    }
    Ok(())
}

