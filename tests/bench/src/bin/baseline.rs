//! Measures a VM from outside and inside: start, stop, key to pixel, idle CPU, memory, disk, network, graphics.
//!   RWSM_ROOT=<copy> baseline <macbench> <results file> [starts]
//! Only for a copy: it refuses a folder whose VMs are linked in from elsewhere.
use rwsm_runtime::{paths, qmp, reims, runtime::{self, Runtime}, ssh};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::mpsc::{channel, Receiver};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
use windows_sys::Win32::System::Threading::*;

const VNC: (&str, u16) = ("127.0.0.1", 5915);
const OPEN: &str = r#"sudo -n /bin/launchctl asuser $(id -u) /usr/bin/sudo -n -u "$(id -un)" "#;

fn seconds(s: u64) -> Duration { Duration::from_secs(s) }
fn ms(d: Duration) -> f64 { d.as_secs_f64() * 1e3 }

/// Median, 5 % and 95 % points.
fn spread(mut v: Vec<f64>) -> String {
    v.sort_by(f64::total_cmp);
    let at = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
    format!("median {:.1}, 5 % {:.1}, 95 % {:.1}, n {}", at(0.5), at(0.05), at(0.95), v.len())
}

/// CPU time a process has used.
fn cpu(pid: u32) -> Duration {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        let mut t = [FILETIME::default(); 4];
        let [a, b, kernel, user] = &mut t;
        assert!(GetProcessTimes(process, a, b, kernel, user) != 0, "no process {pid}");
        CloseHandle(process);
        let ticks = |f: &FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
        Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
    }
}

/// Percent of one core over this time.
fn load(pid: u32, over: Duration) -> f64 {
    let (from, start) = (cpu(pid), Instant::now());
    sleep(over);
    (cpu(pid) - from).as_secs_f64() / start.elapsed().as_secs_f64() * 100.0
}

/// The times at which the VM's screen changed.
fn screen_changes() -> std::io::Result<Receiver<Instant>> {
    fn read<const N: usize>(from: &mut impl Read) -> std::io::Result<[u8; N]> { let mut b = [0; N]; from.read_exact(&mut b)?; Ok(b) }
    let short = |b: &[u8]| u16::from_be_bytes([b[0], b[1]]) as usize;
    let mut vnc = TcpStream::connect(VNC)?;
    vnc.set_nodelay(true)?;
    read::<12>(&mut vnc)?;
    vnc.write_all(b"RFB 003.008\n")?;
    let [kinds] = read(&mut vnc)?;
    vnc.read_exact(&mut vec![0; kinds as usize])?;
    vnc.write_all(&[1])?;
    read::<4>(&mut vnc)?;
    vnc.write_all(&[1])?;
    let about: [u8; 24] = read(&mut vnc)?;
    vnc.read_exact(&mut vec![0; u32::from_be_bytes(about[20..].try_into().unwrap()) as usize])?;
    let size = [about[0], about[1], about[2], about[3]];
    vnc.write_all(&[2, 0, 0, 1, 0, 0, 0, 0])?;
    let request = move |vnc: &mut TcpStream, changes: u8| vnc.write_all(&[3, changes, 0, 0, 0, 0, size[0], size[1], size[2], size[3]]);
    request(&mut vnc, 0)?;
    let (send, changes) = channel();
    std::thread::spawn(move || -> std::io::Result<()> {
        let mut pixels = Vec::new();
        loop {
            let [kind] = read(&mut vnc)?;
            assert_eq!(kind, 0, "unexpected VNC message");
            let head: [u8; 3] = read(&mut vnc)?;
            for _ in 0..short(&head[1..]) {
                let r: [u8; 12] = read(&mut vnc)?;
                pixels.resize(short(&r[4..]) * short(&r[6..]) * 4, 0);
                vnc.read_exact(&mut pixels)?;
            }
            if send.send(Instant::now()).is_err() { return Ok(()); }
            request(&mut vnc, 1)?;
        }
    });
    Ok(changes)
}

/// sshd itself answers, not only the VM's network.
fn sshd_answers(root: &Path) -> bool {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", ssh::port(root))) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
    let mut hello = [0; 4];
    s.read_exact(&mut hello).is_ok() && &hello == b"SSH-"
}

fn wait_for(what: &str, limit: u64, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < seconds(limit), "{what} took more than {limit} s");
        sleep(Duration::from_millis(100));
    }
}

fn key(input: &qmp::Session, key: &str, down: bool) {
    let json = format!(r#"{{"execute":"input-send-event","arguments":{{"events":[{{"type":"key","data":{{"down":{down},"key":{{"type":"qcode","data":"{key}"}}}}}}]}}}}"#);
    input.execute(&json, seconds(2)).expect("a key");
}

fn network(root: &Path) -> String {
    // macOS connects to this PC at the NAT's gateway, sends 1 GiB and takes 1 GiB.
    const SIZE: u64 = 1 << 30;
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let host = std::thread::spawn(move || {
        let (mut s, _) = server.accept().unwrap();
        let (mut buf, mut left, start) = (vec![0; 1 << 20], SIZE, Instant::now());
        while left > 0 { let n = s.read(&mut buf).unwrap(); assert!(n > 0); left -= n as u64; }
        let up = start.elapsed();
        let start = Instant::now();
        for _ in 0..SIZE >> 20 { s.write_all(&buf).unwrap(); }
        s.read_exact(&mut buf[..1]).unwrap();
        (up, start.elapsed())
    });
    let (code, out) = ssh::exec(root, &format!("./macbench net 10.0.2.2:{port}"), seconds(300)).expect("ssh");
    assert_eq!(code, 0, "{out}");
    let (up, down) = host.join().unwrap();
    let rate = |d: Duration| SIZE as f64 / 1e6 / d.as_secs_f64();
    format!("from macOS {:.0} MB/s, to macOS {:.0} MB/s", rate(up), rate(down))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [macbench, results, more @ ..] = &args[..] else { panic!("baseline <macbench> <results file> [starts]") };
    let starts: usize = more.first().map_or(5, |n| n.parse().unwrap());
    let root = std::path::PathBuf::from(std::env::var_os("RWSM_ROOT").expect("RWSM_ROOT names the copy"));
    let vm = Runtime::new(&root);
    let real = |p: &Path| std::fs::canonicalize(p).unwrap();
    assert!(real(vm.vm_dir()).starts_with(real(&root)), "this VM is linked in from another folder: not a copy");
    assert!(real(&vm.vm_dir().join("disk.qcow2")).starts_with(real(&root)));
    // The copy's own list of VMs: the shared one could name the user's Mac.
    reims::register(&root, runtime::VM, vm.vm_dir()).unwrap();
    let list = reims::own_config(&root);
    assert!(std::fs::read_to_string(list.join("vms.toml")).unwrap().contains(&format!("dir = '{}'", vm.vm_dir().display())), "the list names another folder");
    std::env::set_var("REIMS_CTL_CONFIG_DIR", list);
    assert_eq!(vm.pid(), 0, "the copy is running");
    assert!(ssh::port_free(VNC.1), "another VM runs (its screen port is taken)");
    assert!(!paths::setup_running(&root));

    let mut out = std::fs::OpenOptions::new().append(true).create(true).open(results).unwrap();
    let mut note = move |name: &str, value: String| { println!("{name}: {value}"); writeln!(out, "{name}: {value}").unwrap(); };

    let (mut launch, mut answers, mut desktop, mut stop) = (vec![], vec![], vec![], vec![]);
    for i in 0..starts {
        let start = Instant::now();
        vm.ensure_running().expect("start");
        launch.push(start.elapsed().as_secs_f64());
        wait_for("SSH", 300, || sshd_answers(&root));
        answers.push(start.elapsed().as_secs_f64());
        wait_for("the desktop", 300, || ssh::ok(&root, "pgrep -x Dock && pgrep -x Finder", seconds(20)));
        desktop.push(start.elapsed().as_secs_f64());
        println!("start {}: launch {:.1}, ssh {:.1}, desktop {:.1} s", i + 1, launch[i], answers[i], desktop[i]);
        if i + 1 == starts { break; }
        sleep(seconds(20));
        let start = Instant::now();
        vm.shutdown().expect("shutdown");
        stop.push(start.elapsed().as_secs_f64());
        sleep(seconds(3));
    }
    note("Launch of the VM program, s", spread(launch));
    note("Off to SSH, s", spread(answers));
    note("Off to desktop, s", spread(desktop));

    let pid = vm.pid();
    assert!(ssh::copy_in(&root, Path::new(macbench), "macbench"), "copying macbench");
    assert!(ssh::ok(&root, "chmod +x macbench", seconds(20)));
    println!("settling");
    sleep(seconds(180));
    note("Idle CPU, % of one core over 60 s", format!("{:.1}", load(pid, seconds(60))));
    let s = vm.status();
    note("Memory at idle, MiB", format!("working set {}, private {}", s.working_set_mb, s.private_mb));
    vm.pause().unwrap();
    note("Paused CPU, % of one core over 20 s", format!("{:.2}", load(pid, seconds(20))));
    let resume = Instant::now();
    vm.resume().unwrap();
    wait_for("SSH after a pause", 60, || sshd_answers(&root));
    note("Pause to SSH answering, ms", format!("{:.0}", ms(resume.elapsed())));

    vm.qmp().wake();
    let open = format!("rm -f /tmp/keys.txt; echo > /tmp/keys.txt; {OPEN} /usr/bin/open -a TextEdit /tmp/keys.txt");
    assert!(ssh::ok(&root, &open, seconds(60)), "TextEdit");
    sleep(seconds(15));
    let input = qmp::Session::new(vm.vm_dir().join("rwsm-in.sock"), vm.qmp());
    let changes = screen_changes().expect("the screen");
    sleep(seconds(1));
    let (mut delays, mut missed) = (vec![], 0);
    for i in 0..200u64 {
        while changes.try_recv().is_ok() {}
        let start = Instant::now();
        key(&input, "a", true);
        match changes.recv_timeout(Duration::from_millis(200)) { Ok(at) => delays.push(ms(at - start)), Err(_) => missed += 1 }
        key(&input, "a", false);
        // The caret stays lit for about half a second after a key, so its blinking isn't measured. Uneven waits
        // keep the keys from running in step with the screen's refresh.
        sleep(Duration::from_millis(230 + i * 37 % 71));
    }
    note("Key to pixel, ms", format!("{}, unanswered {missed}", spread(delays)));
    let _ = vm.qmp().screendump(&root.join("cache\\keys.ppm"));   // to see that the keys arrived
    ssh::ok(&root, "pkill -9 TextEdit", seconds(20));
    drop(changes);

    note("Network", network(&root));
    for part in ["cpu", "disk", "gpu"] {
        let (code, text) = ssh::exec(&root, &format!("./macbench {part}"), seconds(900)).expect("ssh");
        assert_eq!(code, 0, "{text}");
        for line in text.lines() { if let Some((name, value)) = line.split_once(": ") { note(name, value.into()); } }
    }
    let s = vm.status();
    note("Memory after the tests, MiB", format!("working set {}, private {}", s.working_set_mb, s.private_mb));
    let end = Instant::now();
    vm.shutdown().expect("shutdown");
    stop.push(end.elapsed().as_secs_f64());
    note("Shutdown, s", spread(stop));
}
