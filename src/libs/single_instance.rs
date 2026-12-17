use std::sync::Mutex;

/// 首个实例的互斥量句柄，留着不放，进程退出时由系统回收
static INSTANCE_GUARD: Mutex<Option<isize>> = Mutex::new(None);

/// 同一份 exe 只允许一个界面实例。
///
/// 第二次启动不报错、也不另开窗口，直接把已经在跑的那个窗口叫到前台然后退出：
/// 多开会各自绑一份端口、各自往任务栏塞一个一模一样的按钮，用户根本分不清。
/// 互斥量按 exe 完整路径取哈希，所以不同目录的不同构建（比如 debug 与 release）
/// 互不影响，只有同一个文件重复开才会被拦。
///
/// 返回 `true` 表示「已经有一个实例在跑，本次启动到此为止」。
#[cfg(target_os = "windows")]
pub fn activate_existing() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "C" {
        fn CreateMutexW(sa: *const core::ffi::c_void, owner: i32, name: *const u16) -> isize;
        fn GetLastError() -> u32;
        fn CloseHandle(h: isize) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        fn QueryFullProcessImageNameW(h: isize, flags: u32, buf: *mut u16, size: *mut u32) -> i32;
    }
    #[link(name = "user32")]
    unsafe extern "C" {
        fn EnumWindows(cb: unsafe extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn GetWindow(hwnd: isize, cmd: u32) -> isize;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        fn IsIconic(hwnd: isize) -> i32;
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
    }
    const ERROR_ALREADY_EXISTS: u32 = 183;
    const GW_OWNER: u32 = 4;
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    /// EnumWindows 的收集状态：按 exe 路径认出「另一个自己」的顶层窗口
    struct Search {
        exe: String,
        found: isize,
    }

    unsafe extern "system" fn on_window(hwnd: isize, lparam: isize) -> i32 {
        let search = unsafe { &mut *(lparam as *mut Search) };
        if unsafe { IsWindowVisible(hwnd) } == 0 || unsafe { GetWindow(hwnd, GW_OWNER) } != 0 {
            return 1;
        }
        let mut pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == 0 {
            return 1;
        }
        let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if proc_handle == 0 {
            return 1;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(proc_handle, 0, buf.as_mut_ptr(), &mut len) };
        unsafe { CloseHandle(proc_handle) };
        if ok == 0 {
            return 1;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
        if path == search.exe {
            search.found = hwnd;
            return 0; // 找到就停
        }
        1
    }

    let exe_key = std::env::current_exe()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    // FNV-1a：只用来给互斥量起个不会撞的名字
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in exe_key.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    let name: Vec<u16> = format!("Local\\devroute-{hash:016x}")
        .encode_utf16()
        .chain([0])
        .collect();

    unsafe {
        let handle = CreateMutexW(core::ptr::null(), 0, name.as_ptr());
        // 拿不到互斥量就当没有别的实例，别为了这个把启动拦下来
        if handle == 0 || GetLastError() != ERROR_ALREADY_EXISTS {
            if let Ok(mut guard) = INSTANCE_GUARD.lock() {
                *guard = Some(handle);
            }
            return false;
        }
        CloseHandle(handle);

        let mut search = Search {
            exe: exe_key,
            found: 0,
        };
        EnumWindows(on_window, &mut search as *mut Search as isize);
        if search.found != 0 {
            if IsIconic(search.found) != 0 {
                ShowWindow(search.found, SW_RESTORE);
            }
            ShowWindow(search.found, SW_SHOW);
            SetForegroundWindow(search.found);
        }
        true
    }
}

/// 自动更新重启前先放掉单实例互斥量。
///
/// 旧进程要等新进程起来之后才退出，如果不先放掉，新进程会被自己拦成「第二实例」
/// 直接退出，更新完就变成没有窗口了。
#[cfg(target_os = "windows")]
pub fn release() {
    #[link(name = "kernel32")]
    unsafe extern "C" {
        fn CloseHandle(h: isize) -> i32;
    }
    if let Ok(mut guard) = INSTANCE_GUARD.lock() {
        if let Some(h) = guard.take() {
            unsafe {
                CloseHandle(h);
            }
        }
    }
}

/// 非 Windows 平台没有互斥量，无需处理
#[cfg(not(target_os = "windows"))]
pub fn release() {}

/// 非 Windows 平台没有互斥量和窗口枚举，恒返回「没有别的实例」
#[cfg(not(target_os = "windows"))]
pub fn activate_existing() -> bool {
    false
}
