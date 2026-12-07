use super::*;

/// Extracts fallback proxy directives (e.g. `"PROXY 127.0.0.1:1087; SOCKS5 127.0.0.1:1080; DIRECT;"`)
/// from a local PAC JavaScript body (such as V2rayU / Clash / ShadowsocksX-NG PAC files).
///
/// On macOS, native `CFNetworkExecuteProxyAutoConfigurationURL` evaluates JavaScriptCore first;
/// this parser provides a fast, zero-dependency fallback when native PAC evaluation is unavailable
/// (e.g. Windows `AutoConfigURL` or fallback recovery).
pub fn extract_pac_candidates_from_script(script: &str) -> Vec<ProxyRouteCandidate> {
    let mut out = Vec::new();
    let bytes = script.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let quote = bytes[i];
        if quote == b'"' || quote == b'\'' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != quote {
                if bytes[end] == b'\\' && end + 1 < bytes.len() {
                    end += 2;
                } else {
                    end += 1;
                }
            }
            if end <= bytes.len() && end > start {
                let literal = &script[start..end];
                let upper = literal.to_ascii_uppercase();
                if upper.contains("PROXY ")
                    || upper.contains("SOCKS5 ")
                    || upper.contains("SOCKS ")
                    || upper.contains("HTTPS ")
                {
                    for cand in parse_pac_result_string(literal) {
                        if matches!(cand, ProxyRouteCandidate::Proxy(_)) && !out.contains(&cand) {
                            out.push(cand);
                        }
                    }
                }
            }
            i = (end + 1).min(bytes.len());
        } else {
            i += 1;
        }
    }
    out
}

/// Fetches a loopback-only local PAC URL (e.g., `http://127.0.0.1:1085/pac/proxy.js`) using a
/// raw direct HTTP/1.0 loopback socket with a tight timeout and extracts proxy candidates.
pub(super) fn fetch_loopback_pac_candidates_cached(pac_url: &str) -> Vec<ProxyRouteCandidate> {
    if std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return Vec::new();
    }
    let Ok(parsed) = reqwest::Url::parse(pac_url) else {
        return Vec::new();
    };
    if parsed.scheme() != "http" {
        return Vec::new();
    }
    let Some(host) = parsed.host_str() else {
        return Vec::new();
    };
    if !is_loopback_host(host) {
        return Vec::new();
    }
    let key = pac_url.to_string();
    if let Ok(guard) = LOCAL_PAC_CANDIDATES_CACHE.lock() {
        if let Some((fetched_at, cands)) = guard.get(&key) {
            if fetched_at.elapsed() < SYSTEM_PROXY_CACHE_TTL {
                return cands.clone();
            }
        }
    }

    let cands = fetch_loopback_pac_candidates_uncached(&parsed);
    if let Ok(mut guard) = LOCAL_PAC_CANDIDATES_CACHE.lock() {
        if guard.len() > 32 {
            guard.clear();
        }
        guard.insert(key, (Instant::now(), cands.clone()));
    }
    cands
}

pub(super) fn fetch_loopback_pac_candidates_uncached(
    parsed: &reqwest::Url,
) -> Vec<ProxyRouteCandidate> {
    use std::io::{Read, Write};
    let Some(host) = parsed.host_str() else {
        return Vec::new();
    };
    let port = parsed.port_or_known_default().unwrap_or(80);
    let Ok(mut addrs) = (host, port).to_socket_addrs() else {
        return Vec::new();
    };
    let Some(addr) = addrs.next() else {
        return Vec::new();
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return Vec::new();
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

    let mut path_and_query = parsed.path().to_string();
    if path_and_query.is_empty() {
        path_and_query.push('/');
    }
    if let Some(q) = parsed.query() {
        path_and_query.push('?');
        path_and_query.push_str(q);
    }
    let req = format!(
        "GET {path_and_query} HTTP/1.0\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity(8192);
    let mut chunk = [0u8; 4096];
    const MAX_PAC_BYTES: usize = 256 * 1024;
    while buf.len() < MAX_PAC_BYTES {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    let raw = String::from_utf8_lossy(&buf);
    let body = raw
        .split_once("\r\n\r\n")
        .or_else(|| raw.split_once("\n\n"))
        .map(|(_, b)| b)
        .unwrap_or(&raw);
    extract_pac_candidates_from_script(body)
}

/// Checks quickly (<= 40ms, cached 30s) whether a loopback proxy URL (`127.0.0.1` / `localhost` /
/// `[::1]`) is actively accepting TCP connections. Used to safely promote an active login-shell
/// proxy while skipping stale/closed `~/.zshrc` proxy exports without adding latency.
pub(super) fn is_loopback_proxy_listening(proxy_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(proxy_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if !is_loopback_host(host) {
        return false;
    }
    let port = parsed.port().unwrap_or_else(|| match parsed.scheme() {
        "socks4" | "socks4a" | "socks5" | "socks5h" => 1080,
        "https" => 443,
        _ => 80,
    });
    if port == 0 {
        return false;
    }
    let key = format!("{host}:{port}");
    if let Ok(guard) = LOOPBACK_LISTEN_CACHE.lock() {
        if let Some((checked_at, alive)) = guard.get(&key) {
            if checked_at.elapsed() < SYSTEM_PROXY_CACHE_TTL {
                return *alive;
            }
        }
    }

    let alive = (host, port)
        .to_socket_addrs()
        .ok()
        .map(|addrs| {
            addrs
                .into_iter()
                .any(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(40)).is_ok())
        })
        .unwrap_or(false);

    if let Ok(mut guard) = LOOPBACK_LISTEN_CACHE.lock() {
        if guard.len() > 64 {
            guard.clear();
        }
        guard.insert(key, (Instant::now(), alive));
    }
    alive
}

#[cfg(target_os = "macos")]
pub(super) mod macos_cfnetwork {
    use super::{ProxyRouteCandidate, format_os_proxy_endpoint};
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr;
    use std::time::{Duration, Instant};

    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFURLRef = *const c_void;
    type CFArrayRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFNumberRef = *const c_void;
    type CFErrorRef = *const c_void;
    type CFRunLoopRef = *const c_void;
    type CFRunLoopSourceRef = *const c_void;
    type CFIndex = isize;
    type CFTimeInterval = f64;
    type CFTypeID = usize;
    type CFStringEncoding = u32;
    type CFNumberType = isize;

    const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
    const K_CF_NUMBER_SINT32_TYPE: CFNumberType = 3;
    const PAC_TIMEOUT: Duration = Duration::from_millis(2500);

    #[repr(C)]
    struct CFStreamClientContext {
        version: CFIndex,
        info: *mut c_void,
        retain: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
        release: Option<unsafe extern "C" fn(*mut c_void)>,
        copy_description: Option<unsafe extern "C" fn(*mut c_void) -> CFStringRef>,
    }

    type CFProxyAutoConfigurationResultCallback =
        unsafe extern "C" fn(*mut c_void, CFArrayRef, CFErrorRef);

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFAllocatorDefault: CFAllocatorRef;
        static kCFRunLoopDefaultMode: CFStringRef;

        fn CFRelease(cf: CFTypeRef);
        fn CFEqual(cf1: CFTypeRef, cf2: CFTypeRef) -> u8;
        fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
        fn CFStringGetTypeID() -> CFTypeID;
        fn CFNumberGetTypeID() -> CFTypeID;
        fn CFBooleanGetTypeID() -> CFTypeID;
        fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
        fn CFArrayGetTypeID() -> CFTypeID;
        fn CFURLGetTypeID() -> CFTypeID;
        fn CFDictionaryGetTypeID() -> CFTypeID;

        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: CFStringEncoding,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
        fn CFStringGetMaximumSizeForEncoding(
            length: CFIndex,
            encoding: CFStringEncoding,
        ) -> CFIndex;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: CFIndex,
            encoding: CFStringEncoding,
        ) -> u8;
        fn CFNumberGetValue(
            number: CFNumberRef,
            the_type: CFNumberType,
            value_ptr: *mut c_void,
        ) -> u8;
        fn CFURLCreateWithString(
            allocator: CFAllocatorRef,
            url_string: CFStringRef,
            base_url: CFURLRef,
        ) -> CFURLRef;
        fn CFURLGetString(an_url: CFURLRef) -> CFStringRef;
        fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
        fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> *const c_void;
        fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;

        fn CFRunLoopGetCurrent() -> CFRunLoopRef;
        fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
        fn CFRunLoopRemoveSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
        fn CFRunLoopRunInMode(
            mode: CFStringRef,
            seconds: CFTimeInterval,
            return_after_source_handled: u8,
        ) -> i32;
        fn CFRunLoopStop(rl: CFRunLoopRef);
        fn CFRunLoopSourceInvalidate(source: CFRunLoopSourceRef);
    }

    #[link(name = "SystemConfiguration", kind = "framework")]
    unsafe extern "C" {
        fn SCDynamicStoreCopyProxies(store: CFTypeRef) -> CFDictionaryRef;
    }

    #[link(name = "CFNetwork", kind = "framework")]
    unsafe extern "C" {
        static kCFProxyTypeKey: CFStringRef;
        static kCFProxyHostNameKey: CFStringRef;
        static kCFProxyPortNumberKey: CFStringRef;
        static kCFProxyUsernameKey: CFStringRef;
        static kCFProxyPasswordKey: CFStringRef;
        static kCFProxyAutoConfigurationURLKey: CFStringRef;
        static kCFProxyAutoConfigurationJavaScriptKey: CFStringRef;
        static kCFProxyTypeNone: CFStringRef;
        static kCFProxyTypeHTTP: CFStringRef;
        static kCFProxyTypeHTTPS: CFStringRef;
        static kCFProxyTypeSOCKS: CFStringRef;
        static kCFProxyTypeAutoConfigurationURL: CFStringRef;
        static kCFProxyTypeAutoConfigurationJavaScript: CFStringRef;

        fn CFNetworkCopyProxiesForURL(url: CFURLRef, proxy_settings: CFDictionaryRef)
        -> CFArrayRef;
        fn CFNetworkExecuteProxyAutoConfigurationURL(
            proxy_auto_config_url: CFURLRef,
            target_url: CFURLRef,
            callback: CFProxyAutoConfigurationResultCallback,
            client_context: *mut CFStreamClientContext,
        ) -> CFRunLoopSourceRef;
        fn CFNetworkExecuteProxyAutoConfigurationScript(
            proxy_auto_config_script: CFStringRef,
            target_url: CFURLRef,
            callback: CFProxyAutoConfigurationResultCallback,
            client_context: *mut CFStreamClientContext,
        ) -> CFRunLoopSourceRef;
    }

    struct OwnedCf(CFTypeRef);

    impl OwnedCf {
        fn new(ptr: CFTypeRef) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }
    }

    impl Drop for OwnedCf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn create_cf_string(s: &str) -> Option<OwnedCf> {
        let bytes = s.as_bytes();
        let ptr = unsafe {
            CFStringCreateWithBytes(
                kCFAllocatorDefault,
                bytes.as_ptr(),
                bytes.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        OwnedCf::new(ptr)
    }

    fn create_cf_url(url_str: &str) -> Option<OwnedCf> {
        let s = create_cf_string(url_str)?;
        let ptr = unsafe { CFURLCreateWithString(kCFAllocatorDefault, s.0, ptr::null()) };
        OwnedCf::new(ptr)
    }

    unsafe fn cf_string_to_rust(cf_str: CFStringRef) -> Option<String> {
        if cf_str.is_null() {
            return None;
        }
        unsafe {
            if CFGetTypeID(cf_str) != CFStringGetTypeID() {
                return None;
            }
            let len = CFStringGetLength(cf_str);
            if len <= 0 {
                return Some(String::new());
            }
            let max_size = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
            if max_size <= 0 || max_size > 1024 * 1024 {
                return None;
            }
            let mut buf = vec![0u8; max_size as usize];
            let ok = CFStringGetCString(
                cf_str,
                buf.as_mut_ptr().cast::<c_char>(),
                max_size,
                K_CF_STRING_ENCODING_UTF8,
            );
            if ok == 0 {
                return None;
            }
            let cstr = CStr::from_ptr(buf.as_ptr().cast::<c_char>());
            Some(cstr.to_string_lossy().into_owned())
        }
    }

    unsafe fn dict_string(dict: CFDictionaryRef, key: CFStringRef) -> Option<String> {
        unsafe {
            let val = CFDictionaryGetValue(dict, key);
            cf_string_to_rust(val)
        }
    }

    unsafe fn dict_url_or_string(dict: CFDictionaryRef, key: CFStringRef) -> Option<String> {
        unsafe {
            let val = CFDictionaryGetValue(dict, key);
            if val.is_null() {
                return None;
            }
            let tid = CFGetTypeID(val);
            if tid == CFURLGetTypeID() {
                cf_string_to_rust(CFURLGetString(val))
            } else if tid == CFStringGetTypeID() {
                cf_string_to_rust(val)
            } else {
                None
            }
        }
    }

    unsafe fn dict_port(dict: CFDictionaryRef, key: CFStringRef) -> Option<u16> {
        unsafe {
            let val = CFDictionaryGetValue(dict, key);
            if val.is_null() || CFGetTypeID(val) != CFNumberGetTypeID() {
                return None;
            }
            let mut num: i32 = 0;
            if CFNumberGetValue(
                val,
                K_CF_NUMBER_SINT32_TYPE,
                (&mut num as *mut i32).cast::<c_void>(),
            ) != 0
                && num > 0
                && num <= u16::MAX as i32
            {
                Some(num as u16)
            } else {
                None
            }
        }
    }

    unsafe fn extract_concrete_proxy(dict: CFDictionaryRef, scheme: &str) -> Option<String> {
        unsafe {
            let host = dict_string(dict, kCFProxyHostNameKey)?;
            let port = dict_port(dict, kCFProxyPortNumberKey);
            let mut base = format_os_proxy_endpoint(scheme, &host, port)?;
            if let Some(user) = dict_string(dict, kCFProxyUsernameKey).filter(|u| !u.is_empty()) {
                let pass = dict_string(dict, kCFProxyPasswordKey).unwrap_or_default();
                if let Ok(mut parsed) = reqwest::Url::parse(&base) {
                    let _ = parsed.set_username(&user);
                    if !pass.is_empty() {
                        let _ = parsed.set_password(Some(&pass));
                    }
                    base = parsed.to_string().trim_end_matches('/').to_string();
                }
            }
            Some(base)
        }
    }

    unsafe fn collect_candidates_from_array(
        proxies: CFArrayRef,
        target_url_str: &str,
        allow_pac: bool,
        out: &mut Vec<ProxyRouteCandidate>,
    ) {
        if proxies.is_null() {
            return;
        }
        unsafe {
            let count = CFArrayGetCount(proxies);
            for idx in 0..count {
                let entry = CFArrayGetValueAtIndex(proxies, idx);
                if entry.is_null() || CFGetTypeID(entry) != CFDictionaryGetTypeID() {
                    continue;
                }
                let ptype = CFDictionaryGetValue(entry, kCFProxyTypeKey);
                if ptype.is_null() {
                    continue;
                }
                if CFEqual(ptype, kCFProxyTypeNone) != 0 {
                    if !out.contains(&ProxyRouteCandidate::Direct) {
                        out.push(ProxyRouteCandidate::Direct);
                    }
                } else if CFEqual(ptype, kCFProxyTypeHTTP) != 0
                    || CFEqual(ptype, kCFProxyTypeHTTPS) != 0
                {
                    if let Some(url) = extract_concrete_proxy(entry, "http") {
                        let c = ProxyRouteCandidate::Proxy(url);
                        if !out.contains(&c) {
                            out.push(c);
                        }
                    }
                } else if CFEqual(ptype, kCFProxyTypeSOCKS) != 0 {
                    if let Some(url) = extract_concrete_proxy(entry, "socks5h") {
                        let c = ProxyRouteCandidate::Proxy(url);
                        if !out.contains(&c) {
                            out.push(c);
                        }
                    }
                } else if allow_pac && CFEqual(ptype, kCFProxyTypeAutoConfigurationURL) != 0 {
                    if let Some(pac_url) =
                        dict_url_or_string(entry, kCFProxyAutoConfigurationURLKey)
                    {
                        for c in execute_pac_in_isolated_thread(
                            PacInput::Url(pac_url),
                            target_url_str.to_string(),
                        ) {
                            if !out.contains(&c) {
                                out.push(c);
                            }
                        }
                    }
                } else if allow_pac && CFEqual(ptype, kCFProxyTypeAutoConfigurationJavaScript) != 0
                {
                    if let Some(script) = dict_string(entry, kCFProxyAutoConfigurationJavaScriptKey)
                    {
                        for c in execute_pac_in_isolated_thread(
                            PacInput::Script(script),
                            target_url_str.to_string(),
                        ) {
                            if !out.contains(&c) {
                                out.push(c);
                            }
                        }
                    }
                }
            }
        }
    }

    enum PacInput {
        Url(String),
        Script(String),
    }

    struct PacRunLoopState {
        done: bool,
        target_url: String,
        candidates: Vec<ProxyRouteCandidate>,
    }

    unsafe extern "C" fn pac_result_callback(
        client: *mut c_void,
        proxies: CFArrayRef,
        error: CFErrorRef,
    ) {
        if client.is_null() {
            return;
        }
        unsafe {
            let state = &mut *client.cast::<PacRunLoopState>();
            if error.is_null() && !proxies.is_null() {
                collect_candidates_from_array(
                    proxies,
                    &state.target_url,
                    false,
                    &mut state.candidates,
                );
            }
            state.done = true;
            CFRunLoopStop(CFRunLoopGetCurrent());
        }
    }

    fn execute_pac_in_isolated_thread(
        input: PacInput,
        target_url: String,
    ) -> Vec<ProxyRouteCandidate> {
        // Execute CFNetwork PAC evaluation on a dedicated short-lived OS thread with its own
        // CFRunLoop so it can NEVER interfere with GPUI/AppKit's main runloop.
        std::thread::spawn(move || {
            let Some(cf_target) = create_cf_url(&target_url) else {
                return Vec::new();
            };
            let mut state = PacRunLoopState {
                done: false,
                target_url: target_url.clone(),
                candidates: Vec::new(),
            };
            let mut ctx = CFStreamClientContext {
                version: 0,
                info: (&mut state as *mut PacRunLoopState).cast::<c_void>(),
                retain: None,
                release: None,
                copy_description: None,
            };

            let source = match input {
                PacInput::Url(ref pac_url) => {
                    let Some(cf_pac_url) = create_cf_url(pac_url) else {
                        return Vec::new();
                    };
                    OwnedCf::new(unsafe {
                        CFNetworkExecuteProxyAutoConfigurationURL(
                            cf_pac_url.0,
                            cf_target.0,
                            pac_result_callback,
                            &mut ctx,
                        )
                    })
                }
                PacInput::Script(ref script) => {
                    let Some(cf_script) = create_cf_string(script) else {
                        return Vec::new();
                    };
                    OwnedCf::new(unsafe {
                        CFNetworkExecuteProxyAutoConfigurationScript(
                            cf_script.0,
                            cf_target.0,
                            pac_result_callback,
                            &mut ctx,
                        )
                    })
                }
            };
            let Some(source) = source else {
                return Vec::new();
            };

            unsafe {
                let run_loop = CFRunLoopGetCurrent();
                let mode = kCFRunLoopDefaultMode;
                CFRunLoopAddSource(run_loop, source.0, mode);
                let started = Instant::now();
                while !state.done && started.elapsed() < PAC_TIMEOUT {
                    CFRunLoopRunInMode(mode, 0.05, 1);
                }
                CFRunLoopSourceInvalidate(source.0);
                CFRunLoopRemoveSource(run_loop, source.0, mode);
            }
            state.candidates
        })
        .join()
        .unwrap_or_default()
    }

    unsafe fn dict_bool(dict: CFDictionaryRef, key: &str) -> bool {
        let Some(cf_key) = create_cf_string(key) else { return false; };
        unsafe {
            let val = CFDictionaryGetValue(dict, cf_key.0);
            if val.is_null() { return false; }
            let tid = CFGetTypeID(val);
            if tid == CFNumberGetTypeID() {
                let mut num: i32 = 0;
                CFNumberGetValue(val, K_CF_NUMBER_SINT32_TYPE, (&mut num as *mut i32).cast()) != 0
                    && num != 0
            } else {
                tid == CFBooleanGetTypeID() && CFBooleanGetValue(val) != 0
            }
        }
    }

    unsafe fn dict_str_by_name(dict: CFDictionaryRef, key: &str) -> Option<String> {
        let cf_key = create_cf_string(key)?;
        unsafe { dict_string(dict, cf_key.0) }
    }

    unsafe fn dict_port_by_name(dict: CFDictionaryRef, key: &str) -> Option<u16> {
        let cf_key = create_cf_string(key)?;
        unsafe { dict_port(dict, cf_key.0) }
    }

    unsafe fn dict_string_array(dict: CFDictionaryRef, key: &str) -> Vec<String> {
        let Some(cf_key) = create_cf_string(key) else { return Vec::new(); };
        unsafe {
            let val = CFDictionaryGetValue(dict, cf_key.0);
            if val.is_null() || CFGetTypeID(val) != CFArrayGetTypeID() { return Vec::new(); }
            let count = CFArrayGetCount(val);
            let mut out = Vec::with_capacity(count.max(0) as usize);
            for idx in 0..count {
                if let Some(s) = cf_string_to_rust(CFArrayGetValueAtIndex(val, idx)) {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() { out.push(trimmed.to_string()); }
                }
            }
            out
        }
    }

    unsafe fn dict_proxy_endpoint(
        dict: CFDictionaryRef,
        enable_key: &str,
        host_key: &str,
        port_key: &str,
        scheme: &str,
    ) -> Option<String> {
        unsafe {
            if !dict_bool(dict, enable_key) {
                return None;
            }
            let host = dict_str_by_name(dict, host_key)?;
            let port = dict_port_by_name(dict, port_key);
            format_os_proxy_endpoint(scheme, &host, port)
        }
    }

    /// Reads macOS global proxy settings directly in-process via `SCDynamicStoreCopyProxies`
    /// with zero subprocess forks (replacing `/usr/sbin/scutil --proxy`).
    pub(crate) fn read_system_proxy_config() -> super::SystemProxyConfig {
        let Some(dict) = OwnedCf::new(unsafe { SCDynamicStoreCopyProxies(ptr::null()) }) else {
            return super::SystemProxyConfig::default();
        };
        unsafe {
            let pac_url = if dict_bool(dict.0, "ProxyAutoConfigEnable") {
                dict_str_by_name(dict.0, "ProxyAutoConfigURLString")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            } else {
                None
            };
            super::SystemProxyConfig {
                http_proxy: dict_proxy_endpoint(dict.0, "HTTPEnable", "HTTPProxy", "HTTPPort", "http"),
                https_proxy: dict_proxy_endpoint(dict.0, "HTTPSEnable", "HTTPSProxy", "HTTPSPort", "http"),
                all_proxy: dict_proxy_endpoint(dict.0, "SOCKSEnable", "SOCKSProxy", "SOCKSPort", "socks5h"),
                pac_url,
                no_proxy: dict_string_array(dict.0, "ExceptionsList"),
                exclude_simple_hostnames: dict_bool(dict.0, "ExcludeSimpleHostnames"),
            }
        }
    }

    /// Resolves ordered per-URL proxy candidates using native macOS SystemConfiguration +
    /// CFNetwork (honoring global proxies, per-interface Scoped VPN proxies, `ExceptionsList`,
    /// SOCKS5, and PAC URL / JavaScript auto-configuration).
    pub(crate) fn resolve_candidates_for_url(target_url: &str) -> Option<Vec<ProxyRouteCandidate>> {
        let cf_target = create_cf_url(target_url)?;
        let settings = OwnedCf::new(unsafe { SCDynamicStoreCopyProxies(ptr::null()) })?;
        let proxies = OwnedCf::new(unsafe { CFNetworkCopyProxiesForURL(cf_target.0, settings.0) })?;
        let mut out = Vec::new();
        unsafe {
            collect_candidates_from_array(proxies.0, target_url, true, &mut out);
        }
        Some(out)
    }
}

#[cfg(target_os = "macos")]
pub(super) fn query_os_system_proxy_uncached() -> SystemProxyConfig {
    macos_cfnetwork::read_system_proxy_config()
}

#[cfg(target_os = "windows")]
pub(super) fn query_os_system_proxy_uncached() -> SystemProxyConfig {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match output {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            parse_windows_reg_query_output(&text)
        }
        _ => SystemProxyConfig::default(),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(super) fn query_os_system_proxy_uncached() -> SystemProxyConfig {
    SystemProxyConfig::default()
}

pub(super) fn read_os_system_proxy_cached() -> SystemProxyConfig {
    if std::env::var_os("GPUI_OFFLINE_TEST").is_some() {
        return SystemProxyConfig::default();
    }
    if let Ok(guard) = OS_PROXY_CACHE.lock() {
        if let Some((fetched_at, ref cfg)) = *guard {
            if fetched_at.elapsed() < SYSTEM_PROXY_CACHE_TTL {
                return cfg.clone();
            }
        }
    }
    let fresh = query_os_system_proxy_uncached();
    if let Ok(mut guard) = OS_PROXY_CACHE.lock() {
        *guard = Some((Instant::now(), fresh.clone()));
    }
    fresh
}
