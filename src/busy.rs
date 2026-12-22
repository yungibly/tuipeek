//! Whether the app is working right now.
//!
//! A screen can rest for a moment in the middle of a repaint, while the app
//! computes what to draw next. That looks the same as being done, except that
//! the app is still using the processor (or waiting for its turn).

/// The app and everything it started: a script, then the program, for example.
/// The app leads the session of its terminal, and its children belong to it.
#[cfg(target_os = "linux")]
pub fn family(leader: u32) -> Vec<u32> {
    let Ok(all) = std::fs::read_dir("/proc") else { return vec![leader] };
    all.flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter(|pid| stat(&format!("/proc/{pid}/stat")).is_some_and(|(_, session)| session == leader))
        .collect()
}

#[cfg(target_os = "linux")]
pub fn working(pids: &[u32]) -> bool {
    pids.iter().filter_map(|pid| std::fs::read_dir(format!("/proc/{pid}/task")).ok()).any(|threads| {
        threads.flatten().any(|t| stat(&t.path().join("stat").to_string_lossy()).is_some_and(|(state, _)| state == "R"))
    })
}

/// State and session of a process or thread. Its name comes first, in
/// parentheses, and may itself contain spaces and parentheses.
#[cfg(target_os = "linux")]
fn stat(path: &str) -> Option<(String, u32)> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut fields = text[text.rfind(')')? + 1..].split_whitespace();
    Some((fields.next()?.to_string(), fields.nth(2)?.parse().ok()?))
}

#[cfg(target_os = "macos")]
pub fn family(leader: u32) -> Vec<u32> {
    let mut all = vec![leader];
    let mut next = 0;
    while next < all.len() && all.len() < 64 {
        let mut found = [0i32; 64];
        let size = std::mem::size_of_val(&found) as libc::c_int;
        let n = unsafe { libc::proc_listchildpids(all[next] as libc::pid_t, found.as_mut_ptr().cast(), size) };
        for pid in found.into_iter().take(n.max(0) as usize).filter(|pid| *pid > 0) {
            if !all.contains(&(pid as u32)) {
                all.push(pid as u32);
            }
        }
        next += 1;
    }
    all
}

#[cfg(target_os = "macos")]
pub fn working(pids: &[u32]) -> bool {
    pids.iter().any(|pid| unsafe {
        let mut info: libc::proc_taskinfo = std::mem::zeroed();
        let size = std::mem::size_of_val(&info) as libc::c_int;
        let info_ptr = (&mut info as *mut libc::proc_taskinfo).cast();
        libc::proc_pidinfo(*pid as libc::c_int, libc::PROC_PIDTASKINFO, 0, info_ptr, size) == size && info.pti_numrunning > 0
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_process_at_work_is_told_from_one_that_waits() {
        let mut idle = std::process::Command::new("sleep").arg("20").spawn().unwrap();
        let mut busy = std::process::Command::new("sh").args(["-c", "while :; do :; done"]).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let seen = |pid| (0..20).filter(|_| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            super::working(&[pid])
        }).count();
        let (idle_seen, busy_seen) = (seen(idle.id()), seen(busy.id()));
        idle.kill().unwrap();
        busy.kill().unwrap();
        (idle.wait().unwrap(), busy.wait().unwrap());
        assert!(idle_seen <= 2 && busy_seen >= 15, "idle {idle_seen}, busy {busy_seen} of 20");
    }
}
