//! The gates of phases 1 to 3, on the Mac in the folder that RWSM_ROOT names. `switch` and `setup` only take a copy or an empty folder:
//!   gate switch   starts, stops and changes the graphics both ways; macOS must stay the same Mac
//!   gate cycles <n>  starts and stops macOS n times with a file written each time; the disk has to check
//!                 clean and the file to be there next time. RWSM_QEMU_IMG names qemu-img.exe
//!   gate start    starts macOS and leaves it running; gate stop shuts it down
//!   gate look     saves what is on the running macOS's screen, to %TEMP%\rwsm-gate.ppm
//!   gate parts    pause, the shared screen, sound and the notice about zeros, with RWSM's own engine; about a minute
//!   gate usb      a USB stick that comes, goes while macOS is still busy with it and survives a restart, with RWSM's own engine
//!   gate windows  Calculator as a Windows window over the shared screen: keys to pictures, a pause
//!   gate keys [n]  n keys (100) in TextEdit to their pixels on the shared screen, as baseline.rs measures it with QEMU
//!   gate rate <moving | scroll | mission>  how many pictures a second reach the macOS window in Mac mode, for a moving test picture (macbench of guest/build.sh, in macOS's /tmp), scrolling in Safari, or Mission Control
//!   gate wallpaper <n>     changes macOS's wallpaper n times (50) while apps are open and looks for anything that stands still for over 1 s
//!   gate pause <seconds>   a long pause: macOS, its clock and its network afterwards
//!   gate setup    installs macOS, or carries on with an installation that was interrupted
use rwsm_runtime::graphics::{COMPATIBLE, GPU};
use rwsm_runtime::{compositor::{Compositor, Events}, streamer::Streamer, net, qmp, runtime::{Runtime, State}, setup::Setup, ssh, vm::{config::Toml, frames::Frames}};
use std::path::Path;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

const fn seconds(n: u64) -> Duration { Duration::from_secs(n) }

/// What makes macOS this one Mac to Apple. Only checksums are shown.
const IDENTITY: &str = r#"ioreg -rd1 -c IOPlatformExpertDevice | grep -E '"(IOPlatformSerialNumber|IOPlatformUUID|board-id|model)"'
for n in MLB ROM; do nvram 4D1EDE05-38C7-4A6A-9CC6-4BCCA8B38C14:$n; done; ifconfig en0 | grep ether; diskutil info / | grep -E 'Volume UUID'"#;

fn started(vm: &Runtime, root: &Path) -> (String, String) {
    let start = Instant::now();
    vm.ensure_running().expect("start");
    while !ssh::ok(root, "pgrep -x Dock && pgrep -x Finder", seconds(20)) { assert!(start.elapsed() < seconds(300), "no desktop"); sleep(seconds(1)); }
    let ask = |command| ssh::exec(root, command, seconds(60)).expect("ssh").1;
    let identity = ask(IDENTITY);
    assert_eq!(identity.lines().count(), 8, "a part of the identity is missing: {:?}", identity.lines().map(|l| l.split(['=', '\t']).next()).collect::<Vec<_>>());
    println!("desktop after {:.0} s with {}; screen {}", start.elapsed().as_secs_f64(), vm.graphics(),
        ask("system_profiler SPDisplaysDataType | grep -E 'Chipset|Metal|Resolution' | tr -s ' \\n' ' '"));
    println!("  identity: {}", identity.lines().map(|l| net::hex(&net::sha256(l.as_bytes()))[..8].to_string()).collect::<Vec<_>>().join(" "));
    (identity, Toml::read(vm.vm_dir()).unwrap().text("q35", "opencore").unwrap().into())
}

fn switch(vm: &Runtime, root: &Path) {
    let (first, image) = started(vm, root);
    println!("  OpenCore: {image}");
    for mode in [GPU, COMPATIBLE, GPU] {
        if vm.graphics() != mode { vm.set_graphics(mode, &|| {}).expect("graphics"); }
        if vm.pid() != 0 { let start = Instant::now(); vm.shutdown().expect("shutdown"); println!("off after {:.0} s", start.elapsed().as_secs_f64()); }
        assert_eq!((vm.pid(), vm.graphics().as_str()), (0, mode));
        let (now, image) = started(vm, root);
        assert!(now == first, "macOS became another Mac");
        println!("  OpenCore: {image}");
    }
    vm.shutdown().expect("shutdown");
    println!("PASSED");
}

fn cycles(vm: &Runtime, root: &Path, count: u32) {
    let image = std::env::var("RWSM_QEMU_IMG").expect("RWSM_QEMU_IMG names qemu-img.exe");
    let mut written = String::new();
    for n in 1..=count {
        let start = Instant::now();
        vm.ensure_running().expect("start");
        while !ssh::ok(root, "true", seconds(5)) { assert!(start.elapsed() < seconds(120), "no SSH"); sleep(seconds(1) / 4); }
        let up = start.elapsed().as_secs_f64();
        // Until then macOS doesn't listen to the keys that shut it down.
        while !ssh::ok(root, "pgrep -x Dock && pgrep -x Finder", seconds(20)) { assert!(start.elapsed() < seconds(200), "no desktop"); sleep(seconds(1)); }
        let ask = |command: &str| { let (code, text) = ssh::exec(root, command, seconds(120)).expect("ssh"); assert_eq!(code, 0, "{command}: {text}"); text };
        if n > 1 { assert!(ask("shasum rwsm-gate").starts_with(&written), "macOS lost what it wrote"); }
        written = ask("head -c 100000000 /dev/urandom > rwsm-gate && shasum rwsm-gate").split(' ').next().unwrap().into();
        if n == count { println!("{}", ask("rm rwsm-gate; diskutil verifyVolume / | tail -4; diskutil verifyVolume /System/Volumes/Data | tail -4")); }
        let start = Instant::now();
        vm.shutdown().expect("shutdown");
        let off = start.elapsed().as_secs_f64();
        let check = std::process::Command::new(&image).args(["check", "disk.qcow2"]).current_dir(vm.vm_dir()).output().expect("qemu-img");
        let said = String::from_utf8_lossy(&check.stdout);
        println!("{n:>2}: SSH after {up:.1} s, off after {off:.1} s, {}", said.lines().next().unwrap_or(""));
        assert!(check.status.success(), "the disk isn't clean:\n{said}{}", String::from_utf8_lossy(&check.stderr));
    }
    println!("PASSED");
}

/// Follows the screen for this long as the service does. Gives how often it changed.
fn follow(frames: &Frames, picture: &mut Vec<u8>, time: Duration) -> u32 {
    let (start, size, mut changes) = (Instant::now(), frames.size(), 0);
    picture.resize(size.w * size.h * 4, 0);
    while start.elapsed() < time {
        if frames.copy(size, picture).is_some() { changes += 1; }
        frames.ask();
        frames.wait(Duration::from_millis(500));
    }
    changes
}

/// The picture as a file, to look at.
fn save(frames: &Frames, picture: &[u8]) {
    let mut file = format!("P6 {} {} 255\n", frames.size().w, frames.size().h).into_bytes();
    file.extend(picture.chunks(4).flat_map(|p| [p[2], p[1], p[0]]));
    std::fs::write(std::env::temp_dir().join("rwsm-gate.ppm"), file).unwrap();
}

fn look(vm: &Runtime) {
    let (frames, mut picture) = (Frames::open(vm.pid()).expect("the shared screen"), Vec::new());
    let changes = follow(&frames, &mut picture, seconds(1));
    println!("screen: {:?}, {changes} changes in 1 s", frames.size());
    save(&frames, &picture);
}

fn parts(vm: &Runtime, root: &Path) {
    let ask = |command: &str| ssh::exec(root, command, seconds(30)).expect("ssh");
    if vm.pid() == 0 { started(vm, root); }
    let reply = vm.qmp().execute(r#"{"execute":"query-block"}"#, seconds(5)).expect("query-block");
    assert!(reply.replace(' ', "").contains(r#""detect_zeroes":"on""#), "{reply}");

    let frames = Frames::open(vm.pid()).expect("the shared screen");
    let (size, mut picture) = (frames.size(), Vec::new());
    println!("screen: {size:?}, {} changes in 2 s at rest", follow(&frames, &mut picture, seconds(2)));
    ask("open -a Calculator");
    let busy = follow(&frames, &mut picture, seconds(4));
    save(&frames, &picture);
    ask("pkill -x Calculator");
    follow(&frames, &mut picture, seconds(3));
    // Everything compared once more: what differs now was never told.
    let missed = (0..5).all(|_| { frames.mark(0, &[u64::MAX; 256]); let m = frames.copy(size, &mut picture).is_some(); follow(&frames, &mut picture, seconds(1)); m });
    println!("screen: {busy} changes while an app opened, missed: {missed}");
    assert!(busy > 0 && !missed);

    for time in [1, 1, 1, 15] {
        let start = Instant::now();
        vm.pause().expect("pause");
        let paused = start.elapsed();
        assert_eq!(vm.status().state, State::Paused);
        sleep(seconds(time));
        vm.resume().expect("resume");
        let start = Instant::now();
        assert_eq!(vm.status().state, State::Running);
        let (_, date) = ask("perl -MTime::HiRes=time -e 'print time'");
        let up = start.elapsed();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
        println!("paused {time} s: after {} ms, SSH answers after {} ms, macOS's clock is {:.2} s off", paused.as_millis(), up.as_millis(), date.trim().parse::<f64>().expect("a time") - now);
    }

    println!("{}", ask("system_profiler SPAudioDataType | grep -E '^ {8}[A-Z]|Channels|Default|SampleRate|Transport'; afinfo /System/Library/Sounds/Glass.aiff | grep duration").1);
    let start = Instant::now();
    let (code, said) = ask("afplay -v 0.05 /System/Library/Sounds/Glass.aiff; sleep 1");
    println!("played ({code}) in {:.1} s {said}", start.elapsed().as_secs_f64());
    println!("{}", ask("ls -t /Library/Logs/DiagnosticReports 2>/dev/null | grep -i panic | head -3; uptime").1);
}

fn usb(vm: &Runtime, root: &Path) {
    let ask = |command: &str| ssh::exec(root, command, seconds(60)).expect("ssh");
    let tell = |command: &str, arguments: serde_json::Value| vm.qmp().execute(&serde_json::json!({ "execute": command, "arguments": arguments }).to_string(), seconds(10));
    if vm.pid() == 0 { started(vm, root); }
    println!("a device that isn't there: {}", tell("device_add", serde_json::json!({ "driver": "usb-host", "id": "none", "vendorid": 1, "productid": 1 })).unwrap_err());
    let folder = std::env::temp_dir().join(format!("rwsm-gate-usb-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut n = 1u64;
    let content: Vec<u8> = (0..40 << 20).map(|_| { n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (n >> 56) as u8 }).collect();
    std::fs::write(folder.join("content"), &content).unwrap();
    let _ = tell("device_del", serde_json::json!({ "id": "gate" }));   // of a run that failed
    sleep(seconds(2));
    let plug = || tell("device_add", serde_json::json!({ "driver": "usb-storage", "id": "gate", "folder": folder })).expect("device_add");
    let wait = |there: bool| {
        let start = Instant::now();
        while (ask("ls /Volumes/RWSMFILES/content").0 == 0) != there { assert!(start.elapsed() < seconds(30), "there: {}, {}", !there, ask("diskutil list external; mount").1); sleep(seconds(1) / 5); }
        start.elapsed().as_secs_f64()
    };
    // macOS doesn't let SSH read what is on removable volumes: setup's test in setup.rs does, in Recovery.
    for round in 1..=3 {
        plug();
        println!("{round}: mounted after {:.1} s", wait(true));
        if round == 1 { println!("{}", ask("ioreg -p IOUSB -w0 | cut -c1-90; diskutil info /Volumes/RWSMFILES | grep -E 'Protocol|Read-Only Media|Personality|Removable'").1); }
        if round == 3 { break; }
        tell("device_del", serde_json::json!({ "id": "gate" })).expect("device_del");
        println!("   gone after {:.1} s", wait(false));
    }
    // Pulled out while macOS is still busy with it.
    for time in [20, 100, 300, 600, 900, 1200] {
        tell("device_del", serde_json::json!({ "id": "gate" })).expect("device_del");
        sleep(seconds(1));
        plug();
        sleep(Duration::from_millis(time));
    }
    println!("pulled out early, then mounted after {:.1} s; USB devices: {}", wait(true), ask("ioreg -p IOUSB -w0 | grep -c IOUSBHostDevice").1.trim());
    let start = Instant::now();
    ask("sudo -n shutdown -r now");
    while ssh::ok(root, "true", seconds(2)) { assert!(start.elapsed() < seconds(60), "it doesn't restart"); }
    while !ssh::ok(root, "pgrep -x Dock && pgrep -x Finder", seconds(5)) { assert!(start.elapsed() < seconds(200), "no desktop"); sleep(seconds(1)); }
    println!("desktop {:.0} s after the restart, the stick {:.1} s later", start.elapsed().as_secs_f64(), wait(true));
    tell("device_del", serde_json::json!({ "id": "gate" })).expect("device_del");
    wait(false);
    println!("{}", ask("ls -t /Library/Logs/DiagnosticReports 2>/dev/null | grep -i panic | head -3; uptime").1);
    std::fs::remove_dir_all(folder).unwrap();
    println!("PASSED");
}

fn keys(vm: &Runtime, root: &Path, count: u64) {
    let ask = |command: &str| ssh::exec(root, command, seconds(30)).expect("ssh");
    if vm.pid() == 0 { started(vm, root); }
    ask("echo > /tmp/keys.txt; open -a TextEdit /tmp/keys.txt");
    sleep(seconds(6));
    let input = qmp::Session::new(vm.vm_dir().join("rwsm-in.sock"), vm.qmp());
    let key = |name: &str, down: bool| input.execute(&serde_json::json!({ "execute": "input-send-event", "arguments": { "events": [{ "type": "key", "data": { "down": down, "key": { "type": "qcode", "data": name } } }] } }).to_string(), seconds(2)).map(drop).expect("a key");
    let frames = Frames::open(vm.pid()).expect("the shared screen");
    let (size, mut picture) = (frames.size(), Vec::new());
    follow(&frames, &mut picture, seconds(1));
    let (mut times, mut copies, mut missed) = (Vec::new(), Vec::new(), 0);
    for i in 0..count {
        while frames.copy(size, &mut picture).is_some() {}
        let start = Instant::now();
        key("a", true);
        let seen = loop {
            frames.ask();
            frames.wait(Duration::from_millis(20));
            let begun = Instant::now();
            if frames.copy(size, &mut picture).is_some() { copies.push(begun.elapsed().as_secs_f64() * 1e3); break true; }
            if start.elapsed() > Duration::from_millis(300) { break false; }
        };
        if seen { times.push(start.elapsed().as_secs_f64() * 1e3); } else { missed += 1; print!("{i} "); }
        key("a", false);
        sleep(Duration::from_millis(230 + i * 37 % 71));
    }
    save(&frames, &picture);   // a notification over the text also leaves keys unanswered
    times.sort_by(f64::total_cmp);
    let at = |p: usize| times[(times.len() - 1) * p / 100];
    println!("key to pixel: median {:.1} ms, 5 % {:.1}, 95 % {:.1}, unanswered {missed}; the picture's copy took {:.1} of it", at(50), at(5), at(95), { copies.sort_by(f64::total_cmp); copies[copies.len() / 2] });
    key("spc", true);
    sleep(seconds(1));
    let held = follow(&frames, &mut picture, seconds(4));
    key("spc", false);
    println!("a held key: {:.1} changes a second; macOS repeats every {} x 15 ms", held as f64 / 4.0, ask("defaults read -g KeyRepeat 2>/dev/null || echo 6").1.trim());
    for (name, down) in [("meta_l", true), ("s", true), ("s", false), ("meta_l", false)] { key(name, down); }
    sleep(seconds(2));
    println!("{} of {count} letters arrived", ask("tr -cd a < /tmp/keys.txt | wc -c").1.trim());
    ask("pkill -9 -x TextEdit; rm -f /tmp/keys.txt");
}

/// Sets each wallpaper and measures how long WindowServer and the picture take to answer. Still, dynamic, light and dark, and moving ones take turns.
/// A moving one is no file to choose: its entry goes into the wallpaper's settings, as System Settings writes it. It has to be in macOS already.
const WALLPAPERS: &str = r#"
ObjC.import('AppKit'); ObjC.import('CoreGraphics');
var out = $.NSFileHandle.fileHandleWithStandardOutput;
function say(s) { out.writeData($(s + "\n").dataUsingEncoding(4)); }
var ws = $.NSWorkspace.sharedWorkspace, sc = $.NSScreen.mainScreen, dir = "/System/Library/Desktop Pictures/";
var names = ["Radial Sky Blue.heic", "Sonoma.heic", "Mac Purple.heic", "Big Sur.madesktop", "Solar Gradients.madesktop", "Hello Metallic Blue.madesktop", "Iridescence.madesktop", "The Beach.madesktop", "Monterey Graphic.madesktop", "Radial Green.madesktop"];
var fm = $.NSFileManager.defaultManager, home = ObjC.unwrap($.NSHomeDirectory()) + "/Library/Application Support/com.apple.wallpaper/";
var videos = (ObjC.deepUnwrap(fm.contentsOfDirectoryAtPathError(home + "aerials/videos", null)) || []).filter(function (f) { return /\.mov$/.test(f); });
function moving(id) {
  var file = home + "Store/Index.plist", all = $.NSMutableDictionary.dictionaryWithContentsOfFile(file);
  var about = $.NSPropertyListSerialization.dataWithPropertyListFormatOptionsError($({ assetID: id }), 200, 0, null);
  var choice = $({ Provider: "com.apple.wallpaper.choice.aerials", Files: [], Configuration: about });
  var content = $({ Choices: [choice], Shuffle: "$null", EncodedOptionValues: "$null" });
  var one = $({ Desktop: { Content: content, LastSet: $.NSDate.date, LastUse: $.NSDate.date }, Type: "individual" });
  var none = $({});
  all.setObjectForKey(one, "AllSpacesAndDisplays"); all.setObjectForKey(one, "SystemDefault"); all.setObjectForKey(none, "Displays"); all.setObjectForKey(none, "Spaces");
  var ok = all.writeToFileAtomically(file, true);
  $.NSTask.launchedTaskWithLaunchPathArguments("/usr/bin/killall", $(["WallpaperAgent"]));
  return ok;
}
say("0 0 " + videos.length + " moving ones");
for (var n = 0; n < COUNT; n++) {
  var video = n % 5 == 4 && videos.length, name = video ? videos[n % videos.length] : names[n % names.length], start = Date.now();
  var ok = video ? moving(name.slice(0, -4)) : ws.setDesktopImageURLForScreenOptionsError($.NSURL.fileURLWithPath(dir + name), sc, $(), null);
  var longest = 0;
  while (Date.now() - start < PAUSE) {
    var t = Date.now();
    var l = $.CGWindowListCopyWindowInfo(1, 0);
    longest = Math.max(longest, Date.now() - t);
    delay(0.05);
  }
  say((n + 1) + " " + longest + " " + ok + " " + name);
}
"#;

/// Work for the GPU meanwhile: a shared picture and a shared buffer as large as those of Icon Composer, whose pages lie all over the Mac's memory, then thousands of small pieces, as nothing else would show an announcement that is missed only once in a while.
const LOAD: &str = r#"
ObjC.import('Metal'); ObjC.import('IOSurface');
ObjC.bindFunction('MTLCreateSystemDefaultDevice', ['id', []]);
var d = $.MTLCreateSystemDefaultDevice(), q = d.newCommandQueue, side = 8224, wrong = 0;
function timed(f) { var t = Date.now(), c = q.commandBuffer, e = c.blitCommandEncoder; f(e); e.endEncoding; c.commit; c.waitUntilCompleted; if (c.status != 4) wrong++; return Date.now() - t; }
function about(storage) { var a = $.MTLTextureDescriptor.texture2DDescriptorWithPixelFormatWidthHeightMipmapped(115, side, side, false); a.storageMode = storage; a.usage = 5; return a; }
var s = $.IOSurface.alloc.initWithProperties($({ IOSurfaceWidth: side, IOSurfaceHeight: side, IOSurfaceBytesPerElement: 8, IOSurfacePixelFormat: 0x52476841 }));
var shared = d.newTextureWithDescriptorIosurfacePlane(about(1), s, 0), own = d.newTextureWithDescriptor(about(2)), b = d.newBufferWithLengthOptions(64 << 20, 0);
var all = [timed(function (e) { e.copyFromTextureToTexture(shared, own); }), timed(function (e) { e.copyFromTextureToTexture(own, shared); e.synchronizeResource(shared); }), timed(function (e) { e.fillBufferRangeValue(b, $.NSMakeRange(0, 64 << 20), 7); }), 0];
for (var n = 0; n < 300; n++) all[3] = Math.max(all[3], timed(function (e) { e.fillBufferRangeValue(b, $.NSMakeRange(0, 4096), n); }));
all.concat(wrong).join(" ");
"#;

fn wallpaper(vm: &Runtime, root: &Path, count: u32) {
    let ask = |command: &str| ssh::exec(root, command, seconds(60)).expect("ssh").1;
    if vm.pid() == 0 { started(vm, root); }
    ask(&format!("rm -f /tmp/rwsm-load*; cat > /tmp/load.js <<'END'\n{LOAD}\nEND\nnohup sh -c 'until [ -e /tmp/rwsm-load-end ]; do osascript -l JavaScript /tmp/load.js; sleep 3; done' > /tmp/rwsm-load 2>&1 < /dev/null &\nopen -a Safari; open -a Calculator; open -a TextEdit; open -a Maps; sleep 8"));
    let from = ask("date '+%Y-%m-%d %H:%M:%S'").trim().to_string();
    let frames = Frames::open(vm.pid()).expect("the shared screen");
    let script = WALLPAPERS.replace("COUNT", &count.to_string()).replace("PAUSE", "2000");
    let mut run = ssh::session(root).expect("ssh");
    let mut run = run.arg("osascript -l JavaScript -").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().expect("ssh");
    std::io::Write::write_all(&mut run.stdin.take().unwrap(), script.as_bytes()).unwrap();
    let (tell, lines) = std::sync::mpsc::channel();
    let output = run.stdout.take().unwrap();
    std::thread::spawn(move || for line in std::io::BufRead::lines(std::io::BufReader::new(output)).map_while(Result::ok) { let _ = tell.send(line); });
    let (mut picture, mut slow, mut done) = (Vec::new(), 0, 0);
    let mut last = Instant::now();
    while done < count && last.elapsed() < seconds(30) {
        follow(&frames, &mut picture, seconds(1) / 4);
        for line in lines.try_iter() {
            if line.starts_with("0 ") { println!("{}", &line[4..]); continue; }
            let longest: u32 = line.split(' ').nth(1).and_then(|n| n.parse().ok()).expect("a time");
            (done, last) = (done + 1, Instant::now());
            if longest > 1000 { slow += 1; println!("WindowServer stood still for {longest} ms: {line}"); }
        }
    }
    let _ = run.kill();
    let load = ask("touch /tmp/rwsm-load-end; cat /tmp/rwsm-load");
    // A line for each round: longest times in ms, then how many pieces of work failed.
    let rounds: Vec<Vec<u32>> = load.lines().map(|l| l.split(' ').map_while(|n| n.parse().ok()).collect()).collect();
    let good = !rounds.is_empty() && rounds.iter().all(|r| matches!(r[..], [.., 0] if r.len() == 5));
    if !good { println!("the load: {load}"); }
    let most = |n: usize| rounds.iter().filter_map(|r| r.get(n)).max().copied().unwrap_or(0);
    println!("{} rounds of work for the GPU; longest: a large picture there {} ms, back {} ms, a large buffer {} ms, a small one {} ms", rounds.len(), most(0), most(1), most(2), most(3));
    save(&frames, &picture);
    let log = std::fs::read_to_string(vm.vm_dir().join("logs\\qemu.log")).unwrap_or_default();
    let stuck: Vec<&str> = log.lines().filter(|l| ["didn't announce", "isn't done after", "gave up waiting", "goes on after"].iter().any(|t| l.contains(t))).collect();
    for l in stuck.iter().take(40) { println!("{l}"); }
    // What macOS itself says about GPU work that didn't end within 1 s.
    let waited = ask(&format!("/usr/bin/log show --start '{from}' --style compact --predicate 'process == \"kernel\" AND eventMessage CONTAINS \"wait for\" AND eventMessage CONTAINS \"expired\"' 2>/dev/null | grep -c expired"));
    println!("{done} of {count} wallpapers, {slow} times over 1 s, {} lines about stuck commands, macOS waited over 1 s for the GPU {} times", stuck.len(), waited.trim());
    println!("{}", if done == count && slow == 0 && stuck.is_empty() && waited.trim() == "0" && good { "PASSED" } else { "FAILED" });
}

fn pause(vm: &Runtime, root: &Path, time: Duration) {
    let ask = |command: &str| ssh::exec(root, command, seconds(20)).expect("ssh");
    let boot = ask("sysctl -n kern.boottime | cut -d, -f1").1;
    vm.pause().expect("pause");
    sleep(time);
    let start = Instant::now();
    vm.resume().expect("resume");
    while !ssh::ok(root, "true", seconds(5)) { assert!(start.elapsed() < seconds(60), "SSH doesn't answer"); }
    println!("paused {} s: SSH answers after {:.0} ms", time.as_secs(), start.elapsed().as_secs_f64() * 1e3);
    for wait in [0, 10] {
        sleep(seconds(wait));
        let mac: f64 = ask("perl -MTime::HiRes=time -e 'print time'").1.trim().parse().expect("a time");
        println!("macOS's clock is {:.2} s off", (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64() - mac).abs());
    }
    println!("{}", ask("curl -sS -o /dev/null -m 15 -w 'network: %{http_code}' https://www.apple.com; ls -t /Library/Logs/DiagnosticReports 2>/dev/null | grep -i panic | head -3").1);
    println!("same start of macOS: {}", boot.split("usec").next() == ask("sysctl -n kern.boottime | cut -d, -f1").1.split("usec").next());
}

/// Puts this program's windows in front of all others: Windows takes only about two pictures a second from a window that nobody can see.
fn on_top() {
    use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};
    unsafe extern "system" fn each(window: HWND, _: isize) -> i32 {
        let mut id = 0;
        unsafe {
            GetWindowThreadProcessId(window, &mut id);
            if id == std::process::id() && IsWindowVisible(window) != 0 { SetWindowPos(window, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE); }
        }
        1
    }
    unsafe { EnumWindows(Some(each), 0); }
}

fn windows(vm: &Arc<Runtime>, root: &Path) {
    let start = Instant::now();
    if vm.pid() == 0 { vm.ensure_running().expect("start"); }
    let compositor = Arc::new(Compositor::new());
    let streamer = Streamer::new(root.into(), compositor.clone());
    compositor.start(streamer.clone()).expect("compositor");
    streamer.set_desktop_mode(false);   // a run that failed leaves it on
    streamer.start();
    let wait = |what: &str, limit: u64, done: &dyn Fn() -> bool| { let start = Instant::now(); while !done() { assert!(start.elapsed() < seconds(limit), "{what}: {}", streamer.status_json()); sleep(Duration::from_millis(1)); } start.elapsed().as_secs_f64() * 1e3 };
    wait("the desktop", 120, &|| streamer.desktop_ready());
    println!("app windows ready after {:.0} s", start.elapsed().as_secs_f64());
    streamer.launch_app("com.apple.calculator", "/System/Applications/Calculator.app").expect("launch");
    let find = || streamer.windows_json().as_array().unwrap().iter().find(|w| w["bundle"] == "com.apple.calculator").and_then(|w| w["wid"].as_u64());
    println!("window after {:.0} ms", wait("a window", 90, &|| find().is_some_and(|id| streamer.picture(id as u32).is_some())));
    sleep(seconds(3));
    let id = find().unwrap() | 1 << 40;   // as the streamer's BASE
    let frames = || streamer.status_json()["frames"].as_u64().unwrap();
    let type_keys = |count: usize| {
        let mut times: Vec<f64> = (0..count).map(|n| {
            let (key, before) = (if n % 2 == 0 { 0x31 + (n / 2 % 9) as u32 } else { 0x08 }, frames());
            streamer.key(id, key, true, false);
            let time = wait("a picture after a key", 5, &|| frames() != before);
            streamer.key(id, key, false, false);
            sleep(Duration::from_millis(70 + n as u64 * 37 % 29));   // 83 ms is 5 pictures at 60 Hz: every key then came at the same point of a picture
            time
        }).collect();
        times.sort_by(f64::total_cmp);
        println!("key to picture: median {:.1} ms, 5 % {:.1}, 95 % {:.1}, longest {:.1}", times[count / 2], times[count / 20], times[count * 19 / 20], times[count - 1]);
    };
    streamer.focus(id);
    on_top();
    type_keys(100);
    println!("{}", streamer.status_json());
    assert_eq!(streamer.status_json()["transport"], "memory");
    std::fs::write(std::env::temp_dir().join("rwsm-gate-window.bmp"), streamer.picture(find().unwrap() as u32).unwrap()).unwrap();
    let evidence = || std::fs::metadata(root.join("logs\\macos-silent.log")).map_or(0, |f| f.len());
    let before = evidence();
    vm.pause().expect("pause");
    sleep(seconds(30));
    assert_eq!(evidence(), before, "a pause isn't a silent macOS");
    assert!(!streamer.watching() && find().is_some_and(|id| streamer.picture(id as u32).is_some()), "the window went while macOS was silent");
    vm.resume().expect("resume");
    streamer.kick();
    wait("the window after the pause", 30, &|| streamer.watching() && find().is_some());
    sleep(seconds(2));
    streamer.focus(id);   // with several windows open, another one can be in front after the pause
    on_top();
    type_keys(20);
    let _ = ssh::exec(root, "pkill -x Calculator", seconds(10));
    println!("closed after {:.0} ms", wait("no window", 20, &|| find().is_none()));
    // In desktop mode a new reporter leaves the wallpaper alone; app windows get the flat one back.
    let wallpaper = |set: &str| ssh::exec(root, &format!("osascript -l JavaScript -e 'ObjC.import(\"AppKit\"); var w = $.NSWorkspace.sharedWorkspace, s = $.NSScreen.mainScreen; {set} ObjC.unwrap(w.desktopImageURLForScreen(s).lastPathComponent)'"), seconds(30)).expect("ssh").1.trim().to_string();
    streamer.set_desktop_mode(true);
    // Where the desktop changes its size the reporter starts again, and puts a wallpaper of its own first.
    let start = Instant::now(); while wallpaper("") == "backdrop.png" && start.elapsed() < seconds(5) { sleep(seconds(1) / 4); }
    wallpaper("w.setDesktopImageURLForScreenOptionsError($.NSURL.fileURLWithPath(\"/System/Library/Desktop Pictures/Sonoma.heic\"), s, $(), null);");
    let _ = ssh::exec(root, "pkill -f 'osascript -l JavaScript -$'", seconds(10));
    wait("the reporter's end", 20, &|| !streamer.watching());
    wait("a new reporter", 60, &|| streamer.watching());
    sleep(seconds(2));
    assert_eq!(wallpaper(""), "Sonoma.heic");
    streamer.set_desktop_mode(false);
    wait("the flat wallpaper", 60, &|| wallpaper("") == "backdrop.png");
    streamer.stop();
    compositor.stop();
    println!("PASSED");
}

fn rate(vm: &Arc<Runtime>, root: &Path, what: &str) {
    let ask = |command: &str| ssh::exec(root, command, seconds(30)).expect("ssh").1;
    if vm.pid() == 0 { vm.ensure_running().expect("start"); }
    let compositor = Arc::new(Compositor::new());
    let streamer = Streamer::new(root.into(), compositor.clone());
    compositor.start(streamer.clone()).expect("compositor");
    streamer.start();
    streamer.set_desktop_mode(true);
    let start = Instant::now();
    while !streamer.desktop_ready() || streamer.windows_json().as_array().unwrap().is_empty() { assert!(start.elapsed() < seconds(120), "no desktop"); sleep(seconds(1) / 10); }
    let id = 1 << 40 | 0xffff_ff02u64;   // the desktop's window, as in the streamer
    match what {
        "scroll" => { ask("(echo '<body style=\"font:16px Times\">'; for i in $(seq 4000); do echo \"<p>$i The quick brown fox jumps over the lazy dog, $i times and once more.\"; done) > /tmp/rwsm-rate.html; open -a Safari /tmp/rwsm-rate.html"); sleep(seconds(5)); }
        "mission" => { ask("open -a Safari; open -a TextEdit; open -a Calculator"); sleep(seconds(5)); }
        _ => { println!("{}", ask("nohup /tmp/macbench moving 16 > /tmp/rwsm-rate 2>&1 < /dev/null & sleep 3; cat /tmp/rwsm-rate").trim()); }
    }
    on_top();
    println!("macOS's display: {} Hz", ask(r#"osascript -l JavaScript -e 'ObjC.import("CoreGraphics"); ObjC.import("AppKit"); $.NSScreen.mainScreen.maximumFramesPerSecond'"#).trim());
    let frames = || streamer.status_json()["frames"].as_u64().unwrap();
    let time = seconds(8);
    let (start, first, mut seen, mut last, mut gaps, mut turn) = (Instant::now(), frames(), frames(), Instant::now(), Vec::new(), 0);
    while start.elapsed() < time {
        let now = frames();
        if now != seen { gaps.push(last.elapsed().as_secs_f64() * 1e3); (seen, last) = (now, Instant::now()); }
        let due = start.elapsed().as_millis() as u64 / if what == "scroll" { 8 } else { 1000 };
        if due > turn {
            turn = due;
            match what { "scroll" => streamer.scroll(id, 900, 600, 0.0, if turn / 200 % 2 == 0 { -1.0 } else { 1.0 }), "mission" => { ask("open -a 'Mission Control'"); } _ => {} }
        }
        sleep(Duration::from_millis(1) / 4);
    }
    let rate = (frames() - first) as f64 / start.elapsed().as_secs_f64();
    if what == "mission" && turn % 2 == 1 { ask("open -a 'Mission Control'"); }
    gaps.sort_by(f64::total_cmp);
    let at = |p: usize| gaps.get(gaps.len().saturating_sub(1) * p / 100).copied().unwrap_or(0.0);
    println!("{what}: {rate:.1} pictures a second in the macOS window; between two: median {:.1} ms, 95 % {:.1}, longest {:.1}", at(50), at(95), at(100));
    ask("pkill -f 'macbench moving'; pkill -x Safari TextEdit Calculator; rm -f /tmp/rwsm-rate*");
    streamer.set_desktop_mode(false);
    streamer.stop();
    compositor.stop();
}

fn main() {
    let root = std::path::PathBuf::from(std::env::var_os("RWSM_ROOT").expect("RWSM_ROOT names the copy"));
    let vm = Arc::new(Runtime::new(&root));
    if std::env::args().nth(1).as_deref() == Some("start") { started(&vm, &root); return; }
    if std::env::args().nth(1).as_deref() == Some("stop") { return vm.shutdown().expect("shutdown"); }
    if std::env::args().nth(1).as_deref() == Some("look") { return look(&vm); }
    // gate graphics vmware-svga: as in RWSM's Settings, with the Mac off
    if std::env::args().nth(1).as_deref() == Some("graphics") { return vm.set_graphics(&std::env::args().nth(2).unwrap(), &|| {}).expect("graphics"); }
    // gate click 900 451: a place on a screen of 1920 x 1080
    if std::env::args().nth(1).as_deref() == Some("click") {
        let at = |n| std::env::args().nth(n).unwrap().parse::<i32>().unwrap();
        assert!(vm.qmp().click(at(2) * 32767 / 1920, at(3) * 32767 / 1080));
        return;
    }
    // gate drag 900 451 1100 500 [seconds]: holds the button and goes round between two places on a screen of 1920 x 1080
    if std::env::args().nth(1).as_deref() == Some("drag") {
        let [x, y, x2, y2] = [2, 3, 4, 5].map(|n| std::env::args().nth(n).unwrap().parse::<f64>().unwrap());
        let input = qmp::Session::new(vm.vm_dir().join("rwsm-in.sock"), vm.qmp());
        let send = |events: serde_json::Value| input.execute(&serde_json::json!({ "execute": "input-send-event", "arguments": { "events": events } }).to_string(), seconds(2)).expect("input");
        let to = |x: f64, y: f64| send(serde_json::json!([{ "type": "abs", "data": { "axis": "x", "value": (x * 32767.0 / 1920.0) as i32 } }, { "type": "abs", "data": { "axis": "y", "value": (y * 32767.0 / 1080.0) as i32 } }]));
        let button = |down: bool| send(serde_json::json!([{ "type": "btn", "data": { "button": "left", "down": down } }]));
        let (time, start) = (std::env::args().nth(6).map_or(8.0, |n| n.parse().unwrap()), Instant::now());
        to(x, y); sleep(seconds(1) / 5); button(true); sleep(seconds(1) / 5);
        while start.elapsed().as_secs_f64() < time { let (s, c) = (start.elapsed().as_secs_f64() * 3.0).sin_cos(); to(x + (x2 - x) * (1.0 - c) / 2.0, y + (y2 - y) * (1.0 + s) / 2.0); sleep(Duration::from_millis(4)); }
        button(false);
        return;
    }
    // gate fault: what the service sees in the log
    if std::env::args().nth(1).as_deref() == Some("fault") { return println!("{:?}, {}", vm.gpu_fault(), vm.graphics()); }
    // gate fit: what the service does about a Metal driver that the extension doesn't know
    if std::env::args().nth(1).as_deref() == Some("fit") {
        let (mut fitting, start) = (rwsm_runtime::metal::Fitting::default(), Instant::now());
        while start.elapsed() < seconds(90) { println!("{:?} after {} s, {}", fitting.look(&vm, true), start.elapsed().as_secs(), vm.graphics()); sleep(seconds(5)); }
        return;
    }
    // gate press meta_l spc
    if std::env::args().nth(1).as_deref() == Some("press") {
        let keys = std::env::args().skip(2).collect::<Vec<_>>();
        assert!(vm.qmp().combo(&keys.iter().map(String::as_str).collect::<Vec<_>>(), seconds(1) / 10));
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("cycles") { return cycles(&vm, &root, std::env::args().nth(2).map_or(20, |n| n.parse().unwrap())); }
    if std::env::args().nth(1).as_deref() == Some("parts") { return parts(&vm, &root); }
    if std::env::args().nth(1).as_deref() == Some("usb") { return usb(&vm, &root); }
    if std::env::args().nth(1).as_deref() == Some("keys") { return keys(&vm, &root, std::env::args().nth(2).map_or(100, |n| n.parse().unwrap())); }
    if std::env::args().nth(1).as_deref() == Some("wallpaper") { return wallpaper(&vm, &root, std::env::args().nth(2).map_or(50, |n| n.parse().unwrap())); }
    if std::env::args().nth(1).as_deref() == Some("pause") { return pause(&vm, &root, seconds(std::env::args().nth(2).unwrap().parse().unwrap())); }
    if std::env::args().nth(1).as_deref() == Some("rate") { return rate(&vm, &root, &std::env::args().nth(2).unwrap_or("moving".into())); }
    if std::env::args().nth(1).as_deref() == Some("windows") { return windows(&vm, &root); }
    let real = |p: &Path| std::fs::canonicalize(p).unwrap();
    assert!(!vm.vm_dir().exists() || real(vm.vm_dir()).starts_with(real(&root)), "this VM is linked in from another folder: not a copy");
    if std::env::args().nth(1).as_deref() == Some("switch") { return switch(&vm, &root); }
    assert_eq!(std::env::args().nth(1).as_deref(), Some("setup"), "the gate isn't known");

    let setup = Setup::new(&root, vm.clone());
    println!("{}", setup.plan_json(""));
    setup.begin(true).expect("begin");
    let (start, mut last) = (Instant::now(), String::new());
    loop {
        let (busy, now) = (setup.busy(), setup.to_json());
        let line = format!("{:>3}% {} {} {}", now["percent"], now["state"], now["detail"], now["error"]);
        // The download's and the installation's counters change all the time.
        let shown = line.split(char::is_numeric).collect::<String>();
        if shown != last { println!("{:>5} s {line}", start.elapsed().as_secs()); last = shown; }
        if !busy { break; }
        sleep(seconds(2));
    }
    println!("{}", if setup.to_json()["state"] == "ready" { "PASSED" } else { "FAILED" });
}
