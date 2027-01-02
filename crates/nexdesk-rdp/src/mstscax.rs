// NexDesk, ZNDX Software
//! Microsoft's RDP ActiveX control: one control per STA thread, in a child window of the app.
use crate::ssh::{Ask, SshTarget, Tunnel};
use crate::{Bounds, Event, Failure, Gateway, RdpEngine, RdpSession, SignIn, Target};
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{CreateRectRgn, SetWindowRgn};
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Variant::{VARIANT, VT_DISPATCH};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{
    BOOL, BSTR, GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, Result, implement, interface,
    w,
};
use zeroize::{Zeroize, Zeroizing};

/// The shared state changed: apply position, visibility and closing.
pub(crate) const WM_SYNC: u32 = WM_APP + 1;
pub(crate) const WM_FOCUS_SESSION: u32 = WM_APP + 2;
const WM_LOGGED_IN: u32 = WM_APP + 3;
/// The control disconnected, with the reason in WPARAM.
const WM_DISCONNECTED: u32 = WM_APP + 4;
/// WPARAM 1: the control is reconnecting. 0: it is back.
const WM_RECONNECT: u32 = WM_APP + 5;
const WM_CTRL_ALT_DEL: u32 = WM_APP + 6;
/// The server's screen is there. Its user may still have to answer something before signing in.
const WM_CONNECTED: u32 = WM_APP + 7;
const WM_LEAVE_FULL_SCREEN: u32 = WM_APP + 8;
/// The control could not verify the certificate. Also sent when the user has turned the warning off.
const WM_WARNED: u32 = WM_APP + 9;

const GATEWAY_PORT: u16 = 443;

const TIMER_RESIZE: usize = 1;
const TIMER_CLOSE: usize = 2;

windows_core::link!("atl.dll" "system" fn AtlAxWinInit() -> BOOL);
windows_core::link!("atl.dll" "system" fn AtlAxGetControl(h: HWND, unk: *mut *mut c_void) -> HRESULT);

pub struct MstscaxEngine;

/// What the app wants. The session thread applies it when it gets to it.
#[derive(Default)]
pub(crate) struct Wanted {
    pub window: isize,
    pub bounds: Bounds,
    pub visible: bool,
    pub focus: bool,
    full: bool,
    pub close: bool,
}

pub(crate) type Shared = Arc<Mutex<Wanted>>;

pub(crate) fn lock(shared: &Shared) -> MutexGuard<'_, Wanted> {
    // The data is plain values, so it is still usable after a panic elsewhere.
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Session(Shared);

impl Session {
    pub fn new(bounds: Bounds) -> (Self, Shared) {
        let shared: Shared = Arc::new(Mutex::new(Wanted {
            bounds,
            ..Default::default()
        }));
        (Self(shared.clone()), shared)
    }

    fn update(&self, message: u32, change: impl FnOnce(&mut Wanted)) {
        let mut wanted = lock(&self.0);
        change(&mut wanted);
        let window = wanted.window;
        drop(wanted);
        post(window, message, 0);
    }
}

impl RdpSession for Session {
    fn place(&self, bounds: Bounds) {
        self.update(WM_SYNC, |w| w.bounds = bounds);
    }
    fn set_visible(&self, visible: bool) {
        self.update(WM_SYNC, |w| w.visible = visible);
    }
    fn focus(&self) {
        self.update(WM_FOCUS_SESSION, |w| w.focus = true);
    }
    fn set_full_screen(&self, full: bool) {
        self.update(WM_SYNC, |w| w.full = full);
    }
    fn send_ctrl_alt_del(&self) {
        self.update(WM_CTRL_ALT_DEL, |_| {});
    }
    fn disconnect(&self) {
        self.update(WM_SYNC, |w| w.close = true);
    }
}

/// The same as `MstscaxEngine::open`, through an SSH jump host. `local` is an address of this
/// computer that only this connection uses: Windows remembers an accepted certificate by address.
pub fn open_through_ssh(
    parent: isize,
    bounds: Bounds,
    target: Target,
    jump: SshTarget,
    local: String,
    ask: Ask,
    on_event: Box<dyn Fn(Event) + Send>,
) -> Box<dyn RdpSession> {
    let (session, shared) = Session::new(bounds);
    std::thread::spawn(move || {
        let server = (target.host.as_str(), target.port);
        let (tunnel, port) = match Tunnel::open(jump, &local, server, &shared, &ask) {
            Ok(open) => open,
            Err(failure) => return on_event(Event::Closed(failure)),
        };
        let target = Target {
            host: local,
            port,
            ..target
        };
        let (on_event, outcome) = run(parent, target, &shared, on_event);
        let refused = tunnel.close();
        // The control only sees a closed door, and the jump host knows why.
        on_event(Event::Closed(outcome.map(|failure| match refused {
            Some(refused) if !failure.ended => refused,
            _ => failure,
        })));
    });
    Box::new(session)
}

impl RdpEngine for MstscaxEngine {
    fn open(
        &self,
        parent: isize,
        bounds: Bounds,
        target: Target,
        on_event: Box<dyn Fn(Event) + Send>,
    ) -> Box<dyn RdpSession> {
        let (session, shared) = Session::new(bounds);
        std::thread::spawn(move || {
            let (on_event, outcome) = run(parent, target, &shared, on_event);
            on_event(Event::Closed(outcome));
        });
        Box::new(session)
    }
}

struct Host {
    ax: HWND,
    control: IDispatch,
    shared: Shared,
    on_event: Box<dyn Fn(Event) + Send>,
    follow_window: bool,
    connected: bool,
    warned: bool,
    logged_in: bool,
    /// What the control was last told, to skip telling it again.
    full: bool,
    /// Width, height and scale.
    size: Option<(u32, u32, u32)>,
    closing: bool,
    outcome: Option<Failure>,
}

thread_local! {
    // Never hold this borrow across a COM or window call: both can re-enter wndproc.
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

fn with_host<T>(f: impl FnOnce(&mut Host) -> T) -> Option<T> {
    HOST.with_borrow_mut(|h| h.as_mut().map(f))
}

pub(crate) fn post(window: isize, message: u32, value: usize) {
    if window != 0 {
        // SAFETY: posting is valid from any thread; a stale handle only returns an error.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(window as *mut c_void)),
                message,
                WPARAM(value),
                LPARAM(0),
            )
        };
    }
}

fn failure(error: windows::core::Error) -> Failure {
    Failure {
        text: error.to_string(),
        ..Default::default()
    }
}

/// Runs a whole session on this thread. Returns after every window and COM object is gone.
fn run(
    parent: isize,
    target: Target,
    shared: &Shared,
    on_event: Box<dyn Fn(Event) + Send>,
) -> (Box<dyn Fn(Event) + Send>, Option<Failure>) {
    // SAFETY: initialises COM for this thread; paired with OleUninitialize below.
    if let Err(e) = unsafe { OleInitialize(None) } {
        return (on_event, Some(failure(e)));
    }
    let result = match create(parent, &target, shared) {
        Err(e) => (on_event, Some(failure(e))),
        Ok((window, ax, control)) => {
            HOST.set(Some(Host {
                ax,
                control: control.clone(),
                shared: shared.clone(),
                on_event,
                follow_window: target.resolution.is_none(),
                connected: false,
                warned: false,
                logged_in: false,
                full: false,
                size: None,
                closing: false,
                outcome: None,
            }));
            lock(shared).window = window.0 as isize;
            post(window.0 as isize, WM_SYNC, 0);
            if let Err(e) = connect(&control, target) {
                with_host(|h| h.outcome = Some(failure(e)));
                post(window.0 as isize, WM_CLOSE, 0);
            }
            drop(control);
            message_loop();
            lock(shared).window = 0;
            match HOST.take() {
                Some(host) => (host.on_event, host.outcome),
                None => (Box::new(|_| {}) as Box<dyn Fn(Event) + Send>, None),
            }
        }
    };
    // SAFETY: every COM object this thread owned has been released above.
    unsafe { OleUninitialize() };
    result
}

fn create(parent: isize, target: &Target, shared: &Shared) -> Result<(HWND, HWND, IDispatch)> {
    let bounds = lock(shared).bounds;
    let (width, height) = target.resolution.map_or_else(
        || desktop_size(bounds.width, bounds.height),
        |(width, height)| (i32::from(width), i32::from(height)),
    );
    // SAFETY: plain window creation; class names are static and wndproc has the required signature.
    let (window, ax) = unsafe {
        AtlAxWinInit().ok()?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            lpszClassName: w!("NexDeskSession"),
            ..Default::default()
        };
        RegisterClassW(&class); // Fails harmlessly when another session registered it first.
        let window = CreateWindowExW(
            WS_EX_NOPARENTNOTIFY,
            w!("NexDeskSession"),
            None,
            WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            Some(HWND(parent as *mut c_void)),
            None,
            None,
            None,
        )?;
        let ax = CreateWindowExW(
            WS_EX_NOPARENTNOTIFY,
            w!("AtlAxWin"),
            w!("MsTscAx.MsTscAx.10"),
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN,
            0,
            0,
            bounds.width,
            bounds.height,
            Some(window),
            None,
            None,
            None,
        );
        match ax {
            Ok(ax) => (window, ax),
            Err(e) => {
                let _ = DestroyWindow(window);
                return Err(e);
            }
        }
    };
    let prepare = || -> Result<IDispatch> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: on success the call returns one owned IUnknown reference, which from_raw takes over.
        let unknown = unsafe {
            AtlAxGetControl(ax, &mut raw).ok()?;
            IUnknown::from_raw(raw)
        };
        let control: IDispatch = unknown.cast()?;
        let sink: IMsTscAxEvents = Events {
            window: window.0 as isize,
        }
        .into();
        // SAFETY: the sink implements the event interface; the control keeps its own reference.
        unsafe {
            let points: IConnectionPointContainer = control.cast()?;
            points
                .FindConnectionPoint(&IMsTscAxEvents::IID)?
                .Advise(&sink)?;
        }
        let extra = NonScriptable::new(&control)?;
        extra.set_ui_parent(HWND(parent as *mut c_void))?;
        if matches!(target.sign_in, SignIn::Password | SignIn::RestrictedAdmin) {
            extra.never_prompt()?;
        }
        put(&control, "DesktopWidth", width)?;
        put(&control, "DesktopHeight", height)?;
        // The control's own default is 16.
        put(&control, "ColorDepth", 32)?;
        Ok(control)
    };
    match prepare() {
        Ok(control) => Ok((window, ax, control)),
        Err(e) => {
            // SAFETY: created above on this thread.
            let _ = unsafe { DestroyWindow(window) };
            Err(e)
        }
    }
}

fn connect(control: &IDispatch, target: Target) -> Result<()> {
    put(control, "Server", target.host.as_str())?;
    let (domain, user) = target
        .username
        .split_once('\\')
        .unwrap_or(("", &target.username));
    put(control, "Domain", domain)?;
    put(control, "UserName", user)?;
    let settings = get_object(control, "AdvancedSettings9")?;
    put(&settings, "RDPPort", i32::from(target.port))?;
    // 2 = check the server certificate and ask the user when it cannot be verified.
    put(&settings, "AuthenticationLevel", 2)?;
    put(&settings, "EnableCredSspSupport", true)?;
    // With negotiation on, the control accepts a server that only offers TLS.
    put(&settings, "NegotiateSecurityLayer", !target.require_nla)?;
    put(&settings, "SmartSizing", true)?;
    redirect(&settings, &target)?;
    put(&settings, "ConnectToAdministerServer", target.admin)?;
    without_password(control, target.sign_in)?;
    // In milliseconds. Without it, a session that lost the network looks alive until it is used.
    put(&settings, "KeepAliveInterval", 60_000)?;
    // NexDesk makes its own window full screen and has its own bar there.
    put(&settings, "ContainerHandledFullScreen", 1)?;
    put(&settings, "DisplayConnectionBar", false)?;
    if !target.password.is_empty() {
        put_password(&settings, "ClearTextPassword", target.password)?;
    }
    if let Some(gateway) = target.gateway {
        set_gateway(control, gateway)?;
    }
    // Two first connects at once race inside the control and one fails with "class already exists".
    static CONNECT: Mutex<()> = Mutex::new(());
    let _one_at_a_time = CONNECT.lock().unwrap_or_else(PoisonError::into_inner);
    call(control, "Connect", &mut [])
}

/// Says no to everything that the user has not chosen, because the control shares some by itself.
fn redirect(settings: &IDispatch, target: &Target) -> Result<()> {
    for (name, on) in [
        ("RedirectDrives", target.share_drives),
        ("RedirectClipboard", target.share_clipboard),
        ("RedirectPrinters", target.share_printers),
        ("RedirectSmartCards", target.share_smart_cards),
        ("RedirectPorts", false),
        ("RedirectDevices", false),
        ("RedirectPOSDevices", false),
        ("AudioCaptureRedirectionMode", false),
    ] {
        put(settings, name, on)?;
    }
    // 0 plays on this computer, and 2 nowhere.
    put(
        settings,
        "AudioRedirectionMode",
        if target.sound { 0u32 } else { 2 },
    )
}

#[interface("302d8188-0052-4807-806a-362b628f9ac5")]
unsafe trait IMsRdpExtendedSettings: IUnknown {
    fn put_property(&self, name: *const u16, value: *const VARIANT) -> HRESULT;
}

/// Turns on the way to sign in where the server never gets the password.
fn without_password(control: &IDispatch, sign_in: SignIn) -> Result<()> {
    let name = match sign_in {
        SignIn::Password | SignIn::Windows => return Ok(()),
        SignIn::RestrictedAdmin => "RestrictedLogon",
        SignIn::CredentialGuard => "RedirectedAuthentication",
    };
    let settings: IMsRdpExtendedSettings = control.cast()?;
    let (name, on) = (BSTR::from(name), VARIANT::from(true));
    // SAFETY: both live until the call returns, and the control copies what it keeps.
    unsafe { settings.put_property(name.as_ptr(), &on) }.ok()
}

fn set_gateway(control: &IDispatch, gateway: Gateway) -> Result<()> {
    let settings = get_object(control, "TransportSettings2")?;
    let address = match gateway.port {
        GATEWAY_PORT => gateway.host,
        port => format!("{}:{port}", gateway.host),
    };
    put(&settings, "GatewayHostname", address.as_str())?;
    // 1 = always through the gateway, and with these settings instead of those of Windows.
    put(&settings, "GatewayUsageMethod", 1)?;
    put(&settings, "GatewayProfileUsageMethod", 1)?;
    // 0 = with a password. 4 = Windows asks for what the gateway wants.
    let by_windows = gateway.password.is_empty();
    put(
        &settings,
        "GatewayCredsSource",
        if by_windows { 4 } else { 0 },
    )?;
    let (domain, user) = (gateway.username.split_once('\\')).unwrap_or(("", &gateway.username));
    put(&settings, "GatewayDomain", domain)?;
    put(&settings, "GatewayUsername", user)?;
    if by_windows {
        return Ok(());
    }
    put_password(&settings, "GatewayPassword", gateway.password)
}

fn put_password(settings: &IDispatch, name: &str, password: Zeroizing<Vec<u16>>) -> Result<()> {
    let text = BSTR::from_wide(&password);
    let (start, length) = (text.as_ptr().cast_mut(), text.len());
    let mut args = [VARIANT::from(text)];
    let result = invoke(settings, name, DISPATCH_PROPERTYPUT, &mut args);
    if length > 0 {
        // SAFETY: `args` still owns the string, so it is alive and not shared. Wiped before it is freed.
        unsafe { std::slice::from_raw_parts_mut(start, length) }.zeroize();
    }
    result.map(|_| ())
}

/// Calls that have no dispatch access. The slots come from the type library of mstscax.dll, and COM
/// interfaces never change their layout.
struct NonScriptable(IUnknown);

impl NonScriptable {
    fn new(control: &IDispatch) -> Result<Self> {
        const IMSRDPCLIENT_NON_SCRIPTABLE_5: GUID =
            GUID::from_u128(0x4f6996d5_d7b1_412c_b0ff_063718566907);
        let mut raw = std::ptr::null_mut();
        // SAFETY: on success the call returns one owned reference, which from_raw takes over.
        unsafe {
            control
                .query(&IMSRDPCLIENT_NON_SCRIPTABLE_5, &mut raw)
                .ok()?;
            Ok(Self(IUnknown::from_raw(raw)))
        }
    }

    fn slot(&self, index: usize) -> *const c_void {
        // SAFETY: a COM object starts with a pointer to its method table, which has at least 65 entries.
        unsafe { *(*self.0.as_raw().cast::<*const *const c_void>()).add(index) }
    }

    /// Owner of the certificate warning.
    fn set_ui_parent(&self, parent: HWND) -> Result<()> {
        // SAFETY: slot 15 is put_UIParentWindowHandle(HWND).
        unsafe {
            let put: unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT =
                std::mem::transmute(self.slot(15));
            put(self.0.as_raw(), parent).ok()
        }
    }

    /// Stops the control from asking for passwords itself, which would bypass "remember me" in NexDesk.
    fn never_prompt(&self) -> Result<()> {
        // SAFETY: slot 63 is put_AllowPromptingForCredentials(VARIANT_BOOL).
        unsafe {
            let put: unsafe extern "system" fn(*mut c_void, VARIANT_BOOL) -> HRESULT =
                std::mem::transmute(self.slot(63));
            put(self.0.as_raw(), VARIANT_FALSE).ok()
        }
    }

    fn send_ctrl_alt_del(&self) -> Result<()> {
        // Scan codes; 0x100 marks an extended key.
        let keys = [0x1D, 0x38, 0x153, 0x153, 0x38, 0x1D];
        let up = [
            VARIANT_FALSE,
            VARIANT_FALSE,
            VARIANT_FALSE,
            VARIANT_TRUE,
            VARIANT_TRUE,
            VARIANT_TRUE,
        ];
        // SAFETY: slot 14 is SendKeys(count, key-up flags, key data), and both arrays have `count` entries.
        unsafe {
            let send: unsafe extern "system" fn(
                *mut c_void,
                i32,
                *const VARIANT_BOOL,
                *const i32,
            ) -> HRESULT = std::mem::transmute(self.slot(14));
            send(
                self.0.as_raw(),
                keys.len() as i32,
                up.as_ptr(),
                keys.as_ptr(),
            )
            .ok()
        }
    }
}

fn message_loop() {
    let mut message = MSG::default();
    // SAFETY: standard message loop for the windows created on this thread.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn invoke(
    obj: &IDispatch,
    name: &str,
    flags: DISPATCH_FLAGS,
    args: &mut [VARIANT],
) -> Result<VARIANT> {
    let wide = HSTRING::from(name);
    let wide = PCWSTR(wide.as_ptr());
    let mut id = 0;
    let mut put_id = -3; // DISPID_PROPERTYPUT
    args.reverse(); // COM wants the last argument first.
    let mut params = DISPPARAMS {
        rgvarg: args.as_mut_ptr(),
        cArgs: args.len() as u32,
        ..Default::default()
    };
    if flags == DISPATCH_PROPERTYPUT {
        params.rgdispidNamedArgs = &mut put_id;
        params.cNamedArgs = 1;
    }
    let mut result = VARIANT::default();
    // SAFETY: every pointer refers to a local that outlives both calls, on the control's own thread.
    unsafe {
        obj.GetIDsOfNames(&GUID::zeroed(), &wide, 1, 0x400, &mut id)?;
        let mut info = EXCEPINFO::default();
        let done = obj.Invoke(
            id,
            &GUID::zeroed(),
            0x400,
            flags,
            &params,
            Some(&mut result),
            Some(&mut info),
            None,
        );
        if let Err(e) = done {
            // A control reports its real error in EXCEPINFO, whose strings we own.
            let detail = std::mem::ManuallyDrop::take(&mut info.bstrDescription);
            drop(std::mem::ManuallyDrop::take(&mut info.bstrSource));
            drop(std::mem::ManuallyDrop::take(&mut info.bstrHelpFile));
            let code = if info.scode != 0 {
                HRESULT(info.scode)
            } else {
                e.code()
            };
            let detail = String::from_utf16_lossy(&detail);
            return Err(windows::core::Error::new(code, format!("{name}: {detail}")));
        }
    }
    Ok(result)
}

fn put(obj: &IDispatch, name: &str, value: impl Into<VARIANT>) -> Result<()> {
    invoke(obj, name, DISPATCH_PROPERTYPUT, &mut [value.into()]).map(|_| ())
}

fn get(obj: &IDispatch, name: &str) -> Result<VARIANT> {
    invoke(obj, name, DISPATCH_PROPERTYGET, &mut [])
}

fn get_object(obj: &IDispatch, name: &str) -> Result<IDispatch> {
    let value = get(obj, name)?;
    // SAFETY: the union field is read only when the type tag says it holds an IDispatch.
    unsafe {
        let inner = &value.Anonymous.Anonymous;
        if inner.vt == VT_DISPATCH {
            inner.Anonymous.pdispVal.as_ref().cloned()
        } else {
            None
        }
    }
    .ok_or_else(|| DISP_E_TYPEMISMATCH.into())
}

fn call(obj: &IDispatch, name: &str, args: &mut [VARIANT]) -> Result<()> {
    invoke(obj, name, DISPATCH_METHOD, args).map(|_| ())
}

#[interface("336d5562-efa8-482e-8cb3-c5c0fc7a7db6")]
unsafe trait IMsTscAxEvents: IDispatch {}

/// Turns the control's events into window messages, so they are handled outside the control's own call.
#[implement(IMsTscAxEvents)]
struct Events {
    window: isize,
}

impl IMsTscAxEvents_Impl for Events_Impl {}

impl IDispatch_Impl for Events_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> {
        Ok(0)
    }
    fn GetTypeInfo(&self, _: u32, _: u32) -> Result<ITypeInfo> {
        Err(E_NOTIMPL.into())
    }
    fn GetIDsOfNames(
        &self,
        _: *const GUID,
        _: *const PCWSTR,
        _: u32,
        _: u32,
        _: *mut i32,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Invoke(
        &self,
        id: i32,
        _: *const GUID,
        _: u32,
        _: DISPATCH_FLAGS,
        params: *const DISPPARAMS,
        _: *mut VARIANT,
        _: *mut EXCEPINFO,
        _: *mut u32,
    ) -> Result<()> {
        // SAFETY: COM passes a valid DISPPARAMS; the argument is read only when cArgs says it exists.
        let arg = unsafe {
            params
                .as_ref()
                .filter(|p| p.cArgs > 0 && !p.rgvarg.is_null())
                .and_then(|p| i32::try_from(&*p.rgvarg).ok())
        };
        match id {
            2 => post(self.window, WM_CONNECTED, 0),
            3 => post(self.window, WM_LOGGED_IN, 0),
            4 => post(
                self.window,
                WM_DISCONNECTED,
                arg.unwrap_or(0) as u32 as usize,
            ),
            9 => post(self.window, WM_LEAVE_FULL_SCREEN, 0),
            18 => post(self.window, WM_WARNED, 0),
            17 | 34 => post(self.window, WM_RECONNECT, 1),
            33 => post(self.window, WM_RECONNECT, 0),
            _ => {}
        }
        Ok(())
    }
}

/// RDP accepts 200 to 8192 pixels and needs an even width.
fn desktop_size(width: i32, height: i32) -> (i32, i32) {
    (width.clamp(200, 8192) & !1, height.clamp(200, 8192))
}

fn update_resolution(window: HWND) {
    // A hidden session waits until it is shown, so one resize does not disturb every server.
    let Some(Some(control)) = with_host(|h| {
        (h.logged_in && h.follow_window && lock(&h.shared).visible).then(|| h.control.clone())
    }) else {
        return;
    };
    let mut r = RECT::default();
    // SAFETY: reads size and DPI of our own window.
    let scale = unsafe {
        let _ = GetClientRect(window, &mut r);
        GetDpiForWindow(window) * 100 / 96
    };
    let (width, height) = desktop_size(r.right, r.bottom);
    let (width, height) = (width as u32, height as u32);
    let size = Some((width, height, scale));
    if with_host(|h| std::mem::replace(&mut h.size, size)) == Some(size) {
        return;
    }
    let mut args = [width, height, width, height, 0, scale, 100].map(VARIANT::from);
    // Servers before 2012 R2 refuse this. SmartSizing then scales the picture instead.
    let _ = call(&control, "UpdateSessionDisplaySettings", &mut args);
}

fn sync(window: HWND) {
    let Some(shared) = with_host(|h| h.shared.clone()) else {
        return;
    };
    let (b, visible, close, focus) = {
        let w = lock(&shared);
        (w.bounds, w.visible, w.close, w.focus)
    };
    let show = if visible {
        SWP_SHOWWINDOW
    } else {
        SWP_HIDEWINDOW
    };
    let order = if visible {
        SWP_NOACTIVATE
    } else {
        SWP_NOACTIVATE | SWP_NOZORDER
    };
    // SAFETY: moves our own window.
    let _ = unsafe {
        SetWindowPos(
            window,
            Some(HWND_TOP),
            b.x,
            b.y,
            b.width,
            b.height,
            show | order,
        )
    };
    if visible {
        // SAFETY: restarts a timer on our own window.
        unsafe { SetTimer(Some(window), TIMER_RESIZE, 300, None) };
    }
    apply_full_screen();
    if focus {
        take_focus();
    }
    if close {
        disconnect(window);
    }
}

fn apply_full_screen() {
    let change = with_host(|h| {
        let full = lock(&h.shared).full;
        (h.connected && std::mem::replace(&mut h.full, full) != full)
            .then(|| (h.control.clone(), full))
    });
    if let Some(Some((control, full))) = change {
        // Without it the keys stay on this computer, as in a normal window.
        let _ = put(&control, "FullScreen", full);
        hide_own_bar();
        keyboard_taken();
    }
}

fn take_focus() {
    // Hidden windows cannot take focus, so a request may wait for the next sync.
    let ax = with_host(|h| {
        let mut wanted = lock(&h.shared);
        (wanted.visible && std::mem::take(&mut wanted.focus)).then_some(h.ax)
    });
    if let Some(Some(ax)) = ax {
        // SAFETY: ax was created on this thread; ATL forwards focus to the control.
        let _ = unsafe { SetFocus(Some(ax)) };
        keyboard_taken();
    }
}

/// The control shows its own bar for a few seconds in full screen, even with DisplayConnectionBar off.
fn hide_own_bar() {
    let mut bar = None;
    // SAFETY: only windows of this thread are changed. Windows takes over the region, and an empty
    // one leaves nothing to see or click.
    unsafe {
        while let Ok(next) = FindWindowExW(None, bar, w!("BBarWindowClass"), None) {
            if GetWindowThreadProcessId(next, None) == GetCurrentThreadId() {
                SetWindowRgn(next, Some(CreateRectRgn(0, 0, 0, 0)), false);
            }
            bar = Some(next);
        }
    }
}

/// The control listens to the whole keyboard while it has focus in full screen.
fn keyboard_taken() {
    if with_host(|h| h.full) == Some(true) {
        notify(Event::KeyboardTaken);
    }
}

fn notify(event: Event) {
    with_host(|h| (h.on_event)(event));
}

/// The control also calls a server authenticated when the user accepted its certificate anyway.
fn is_verified() -> bool {
    let Some((control, false)) = with_host(|h| (h.control.clone(), h.warned)) else {
        return false;
    };
    // 0 means that nothing vouched for the server: no trusted certificate and no Kerberos.
    get_object(&control, "AdvancedSettings9")
        .and_then(|settings| get(&settings, "AuthenticationType"))
        .and_then(|kind| u32::try_from(&kind))
        .is_ok_and(|kind| kind != 0)
}

fn disconnect(window: HWND) {
    let Some(Some(control)) =
        with_host(|h| (!std::mem::replace(&mut h.closing, true)).then(|| h.control.clone()))
    else {
        return;
    };
    let connected = get(&control, "Connected")
        .and_then(|v| i32::try_from(&v))
        .unwrap_or(0)
        != 0;
    if connected && call(&control, "Disconnect", &mut []).is_ok() {
        // SAFETY: timer on our own window, in case the disconnect event never arrives.
        unsafe { SetTimer(Some(window), TIMER_CLOSE, 2000, None) };
    } else {
        post(window.0 as isize, WM_CLOSE, 0);
    }
}

/// Whether the user ended the session, here or on the server, and so needs no explanation.
fn by_user(reason: i32, extended: i32) -> bool {
    // Extended 2 and 12: signed out. 11: chose to disconnect. The others tell that someone else did
    // it, such as an administrator (1), a time limit (3, 4) or a new session of the same user (5).
    matches!(reason, 1 | 2) && matches!(extended, 0 | 2 | 11 | 12)
}

fn disconnected(window: HWND, reason: i32) {
    let Some((control, closing, signed_in)) =
        with_host(|h| (h.control.clone(), h.closing, h.logged_in))
    else {
        return;
    };
    let extended = get(&control, "ExtendedDisconnectReason")
        .and_then(|v| i32::try_from(&v))
        .unwrap_or(0);
    if !closing && !by_user(reason, extended) {
        let mut args = [reason as u32, extended as u32].map(VARIANT::from);
        let text = invoke(&control, "GetErrorDescription", DISPATCH_METHOD, &mut args)
            .and_then(|v| BSTR::try_from(&v))
            .map(|t| String::from_utf16_lossy(&t))
            .unwrap_or_default();
        // 2055: wrong password. 2567: unknown user. 264: timed out. 516: no connection.
        // The gateway has its own reasons: 1, 0x15 and 0x1a are a wrong user name or password.
        let gateway = reason >> 24 == 3;
        let bad_login = matches!(reason, 2055 | 2567 | 0x300_0001 | 0x300_0015 | 0x300_001a);
        let failure = Failure {
            gateway,
            bad_login,
            wrong_password: bad_login,
            unreachable: matches!(reason, 264 | 516),
            ended: signed_in && !bad_login,
            // An extended reason means that someone decided it. 3: the server ended it.
            dropped: signed_in && !bad_login && extended == 0 && reason > 3,
            text: format!("{} ({reason}/{extended})", text.trim())
                .trim()
                .to_owned(),
            ..Default::default()
        };
        with_host(|h| h.outcome = Some(failure));
    }
    // SAFETY: our own window, outside any call from the control.
    let _ = unsafe { DestroyWindow(window) };
}

extern "system" fn wndproc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_SIZE => {
            if let Some(ax) = with_host(|h| h.ax) {
                let (width, height) = ((l.0 & 0xffff) as i32, ((l.0 >> 16) & 0xffff) as i32);
                // SAFETY: resizes a child window of this thread and restarts our timer.
                unsafe {
                    let _ =
                        SetWindowPos(ax, None, 0, 0, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
                    SetTimer(Some(window), TIMER_RESIZE, 300, None);
                }
            }
        }
        WM_TIMER => {
            // SAFETY: stops a timer on our own window.
            let _ = unsafe { KillTimer(Some(window), w.0) };
            match w.0 {
                TIMER_RESIZE => update_resolution(window),
                TIMER_CLOSE => post(window.0 as isize, WM_CLOSE, 0),
                _ => {}
            }
        }
        WM_SYNC => sync(window),
        WM_FOCUS_SESSION => take_focus(),
        WM_CONNECTED => {
            with_host(|h| h.connected = true);
            apply_full_screen();
            notify(Event::Connected {
                verified: is_verified(),
            });
        }
        WM_WARNED => {
            with_host(|h| h.warned = true);
        }
        WM_LOGGED_IN => {
            with_host(|h| h.logged_in = true);
            update_resolution(window);
        }
        WM_LEAVE_FULL_SCREEN => notify(Event::LeaveFullScreen),
        WM_RECONNECT => {
            // The server may have forgotten the size.
            with_host(|h| h.size = None);
            notify(if w.0 == 1 {
                Event::Reconnecting
            } else {
                Event::Reconnected
            });
        }
        WM_CTRL_ALT_DEL => {
            if let Some((ax, control)) = with_host(|h| (h.ax, h.control.clone())) {
                // SAFETY: ax was created on this thread. The control only sends keys while it has focus.
                let _ = unsafe { SetFocus(Some(ax)) };
                // Fails only when the session is already going away.
                let _ = NonScriptable::new(&control).and_then(|c| c.send_ctrl_alt_del());
            }
        }
        WM_DISCONNECTED => disconnected(window, w.0 as i32),
        WM_NCDESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
        }
        // SAFETY: default handling with the arguments Windows gave us.
        _ => return unsafe { DefWindowProcW(window, message, w, l) },
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> (IDispatch, IDispatch) {
        // SAFETY: plain COM on this thread, which the process ends without cleaning up.
        let control: IDispatch = unsafe {
            OleInitialize(None).unwrap();
            let class = CLSIDFromProgID(w!("MsTscAx.MsTscAx.10")).unwrap();
            CoCreateInstance(&class, None, CLSCTX_INPROC_SERVER).unwrap()
        };
        let settings = get_object(&control, "AdvancedSettings9").unwrap();
        (control, settings)
    }

    #[test]
    fn the_control_shares_only_what_the_user_chose() {
        let (_control, settings) = settings();
        let names = [
            "RedirectDrives",
            "RedirectClipboard",
            "RedirectPrinters",
            "RedirectSmartCards",
            "RedirectPorts",
            "RedirectDevices",
            "RedirectPOSDevices",
            "AudioCaptureRedirectionMode",
        ];
        let now = || names.map(|n| bool::try_from(&get(&settings, n).unwrap()).unwrap());
        println!(
            "Microsoft's own defaults: {:?}",
            names.iter().zip(now()).collect::<Vec<_>>()
        );
        let sound = || u32::try_from(&get(&settings, "AudioRedirectionMode").unwrap()).unwrap();
        println!("sound: {}", sound());
        let mut target = Target {
            host: String::new(),
            port: 3389,
            username: String::new(),
            password: Zeroizing::default(),
            gateway: None,
            resolution: None,
            require_nla: true,
            share_drives: false,
            share_clipboard: false,
            share_printers: false,
            share_smart_cards: false,
            sound: false,
            admin: false,
            sign_in: SignIn::Password,
        };
        redirect(&settings, &target).unwrap();
        assert_eq!((now(), sound()), ([false; 8], 2));
        target.share_printers = true;
        target.sound = true;
        redirect(&settings, &target).unwrap();
        assert_eq!(
            (now(), sound()),
            ([false, false, true, false, false, false, false, false], 0)
        );
    }

    #[test]
    fn the_control_can_sign_in_without_giving_the_password_away() {
        let (control, settings) = settings();
        put(&settings, "ConnectToAdministerServer", true).unwrap();
        put(&settings, "KeepAliveInterval", 60_000).unwrap();
        for way in [SignIn::RestrictedAdmin, SignIn::CredentialGuard] {
            without_password(&control, way).unwrap();
        }
        // A name that the control does not know fails, so the names above are right.
        let extended: IMsRdpExtendedSettings = control.cast().unwrap();
        let (name, on) = (BSTR::from("NoSuchSetting"), VARIANT::from(true));
        // SAFETY: both live until the call returns.
        assert!(unsafe { extended.put_property(name.as_ptr(), &on) }.is_err());
    }

    #[test]
    fn only_what_the_user_did_ends_without_a_word() {
        for (reason, extended) in [(1, 0), (2, 0), (2, 11), (2, 12)] {
            assert!(by_user(reason, extended));
        }
        for (reason, extended) in [(2, 5), (1, 1), (2, 3), (3, 0), (264, 0)] {
            assert!(!by_user(reason, extended));
        }
    }

    #[test]
    fn a_certificate_that_windows_could_not_verify_is_noticed() {
        // SAFETY: a hidden window of a built-in class, owned by this thread.
        let window = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("Static"),
                None,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let events: IMsTscAxEvents = Events {
            window: window.0 as isize,
        }
        .into();
        let mut message = MSG::default();
        // SAFETY: 18 is OnAuthenticationWarningDisplayed and has no arguments; the rest is on this thread.
        let noticed = unsafe {
            events
                .Invoke(
                    18,
                    &GUID::zeroed(),
                    0,
                    DISPATCH_METHOD,
                    &DISPPARAMS::default(),
                    None,
                    None,
                    None,
                )
                .unwrap();
            PeekMessageW(&mut message, Some(window), WM_WARNED, WM_WARNED, PM_REMOVE)
        };
        assert!(noticed.as_bool());
    }
}
