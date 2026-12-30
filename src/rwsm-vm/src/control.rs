//! What RWSM tells a running VM: keys, clicks, pictures, power. The commands are those of QEMU's control
//! connection (QMP) that `qmp.rs` in rwsm-runtime sends, one JSON object a line.
use crate::chipset::Legacy;
use rwsm_runtime::vm::image::Disk;
use crate::hv::{End, Machine};
use crate::passed::{self, Devices};
use crate::screen::Screen;
use crate::stick::Stick;
use crate::usb::{key, Input, Usb};
use rwsm_runtime::qmp;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// The parts of the running VM. A restart makes new ones.
#[derive(Clone)]
pub struct Parts { pub machine: Arc<Machine>, pub usb: Arc<Usb>, pub screen: Arc<Screen>, pub legacy: Arc<Legacy>, pub disks: Vec<Arc<Disk>> }

pub type Current = Arc<Mutex<Option<Parts>>>;

/// RWSM keeps a connection of its own for input and one for pictures.
pub const SOCKETS: [&str; 3] = ["qmp.sock", "rwsm-in.sock", "rwsm-cap.sock"];

pub fn listen(folder: &Path, current: &Current) -> Result<(), String> {
    let devices = Arc::new(Devices::default());
    for name in SOCKETS {
        let path = folder.join(name);
        let _ = std::fs::remove_file(&path);   // of a VM that ended without its goodbye
        let server = qmp::Server::new(&path).ok_or_else(|| format!("{} can't be made", path.display()))?;
        let (current, devices) = (current.clone(), devices.clone());
        std::thread::spawn(move || while let Some(client) = server.accept() {
            let (current, devices) = (current.clone(), devices.clone());
            std::thread::spawn(move || serve(client, &current, &devices));
        });
    }
    Ok(())
}

fn serve(mut client: std::net::TcpStream, current: &Current, devices: &Devices) {
    let Ok(reader) = client.try_clone() else { return };
    let mut say = |v: Value| client.write_all(format!("{v}\r\n").as_bytes()).is_ok();
    if !say(json!({"QMP": {"version": {"qemu": {"micro": 0, "minor": 0, "major": 0}, "package": "RWSM"}, "capabilities": []}})) { return; }
    for line in BufReader::new(reader).lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() { continue; }
        let request: Value = serde_json::from_str(&line).unwrap_or_default();
        let mut reply = match execute(request["execute"].as_str().unwrap_or(""), &request["arguments"], current, devices) {
            Ok(v) => json!({"return": v}),
            Err(why) => json!({"error": {"class": "GenericError", "desc": why}}),
        };
        if let Some(id) = request.get("id") { reply["id"] = id.clone(); }
        if !say(reply) { return; }
    }
}

fn execute(command: &str, a: &Value, current: &Current, devices: &Devices) -> Result<Value, String> {
    if command == "qmp_capabilities" { return Ok(json!({})); }
    let p = current.lock().unwrap().clone().ok_or("the VM is starting")?;
    match command {
        "query-status" => { let paused = p.machine.stop.paused(); return Ok(json!({"status": if paused { "paused" } else { "running" }, "running": !paused})); }
        "stop" => {
            p.machine.pause()?;
            // It may stay so until this PC is turned off.
            for d in &p.disks { d.flush().map_err(|e| format!("the disk can't be written: {e}"))?; }
        }
        "cont" => p.machine.stop.pause(false),
        // block.rs takes zeros as free space.
        "query-block" => return Ok(json!([{"device": "disk", "inserted": {"detect_zeroes": "on"}}])),
        "device_add" => {
            let id = a["id"].as_str().ok_or("no id")?;
            let number = |name: &str| a[name].as_u64();
            match a["driver"].as_str() {
                Some("usb-host") => {
                    let (vendor, product) = (number("vendorid").ok_or("no vendorid")? as u16, number("productid").ok_or("no productid")? as u16);
                    let place = number("hostbus").zip(number("hostaddr")).map(|(bus, address)| (bus as u8, address as u8));
                    devices.add(id, current, move |usb| passed::plug(usb, vendor, product, place))?;
                }
                Some("usb-storage") => {
                    let folder = std::path::PathBuf::from(a["folder"].as_str().ok_or("no folder")?);
                    devices.add(id, current, move |usb| usb.plug(Stick::new(usb, &folder, "RWSMFILES")?).ok_or("no USB port is free".into()))?;
                }
                _ => return Err("unknown driver".into()),
            }
        }
        "device_del" => devices.remove(a["id"].as_str().ok_or("no id")?)?,
        "input-send-event" => p.usb.input(&events(&a["events"])?),
        "send-key" => {
            let keys = a["keys"].as_array().into_iter().flatten().map(|k| k["data"].as_str().and_then(key).ok_or_else(|| format!("unknown key {k}"))).collect::<Result<Vec<_>, _>>()?;
            p.usb.input(&keys.iter().map(|&k| Input::Key(k, true)).collect::<Vec<_>>());
            std::thread::sleep(std::time::Duration::from_millis(a["hold-time"].as_u64().unwrap_or(100).min(10_000)));
            p.usb.input(&keys.iter().rev().map(|&k| Input::Key(k, false)).collect::<Vec<_>>());
        }
        "screendump" => {
            let (w, h, rgb) = p.screen.picture();
            let file = a["filename"].as_str().ok_or("no filename")?;
            std::fs::write(file, [format!("P6\n{w} {h}\n255\n").as_bytes(), &rgb].concat()).map_err(|e| format!("{file} can't be written: {e}"))?;
        }
        "system_powerdown" => p.legacy.power_button(),
        "system_reset" => p.machine.stop.set(End::Reset),
        "quit" => p.machine.stop.set(End::Off),
        _ => return Err(format!("unknown command {command}")),
    }
    Ok(json!({}))
}

fn events(list: &Value) -> Result<Vec<Input>, String> {
    let one = |e: &Value| {
        let (d, down) = (&e["data"], e["data"]["down"].as_bool().unwrap_or(false));
        Some(match e["type"].as_str()? {
            "key" => Input::Key(key(d["key"]["data"].as_str()?)?, down),
            "abs" => Input::Place(d["axis"] == "x", d["value"].as_i64()?.clamp(0, 0x7fff) as u16),
            "btn" => match d["button"].as_str()? {
                "left" => Input::Button(1, down), "right" => Input::Button(2, down), "middle" => Input::Button(4, down),
                // The press is the notch.
                "wheel-up" => Input::Wheel(down as i8), "wheel-down" => Input::Wheel(-(down as i8)),
                _ => return None,
            },
            _ => return None,
        })
    };
    list.as_array().ok_or("no events")?.iter().map(|e| one(e).ok_or_else(|| format!("unknown event {e}"))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_rwsms_commands() {
        use rwsm_runtime::streamer::input::{batches, Button, Event};
        let read = |e: &[Event]| batches(e).iter().map(|b| { let v: Value = serde_json::from_str(&b.command()).unwrap(); events(&v["arguments"]["events"]).unwrap() }).collect::<Vec<_>>();
        assert_eq!(read(&[Event::Move(5, 32767), Event::Button(Button::Right, true), Event::Notch(false), Event::Key("meta_l", true)]),
            [vec![Input::Place(true, 5), Input::Place(false, 32767), Input::Button(2, true)], vec![Input::Wheel(-1), Input::Wheel(0)], vec![Input::Key(0xe3, true)]]);
        assert!(events(&json!([{"type": "key", "data": {"down": true, "key": {"type": "qcode", "data": "what"}}}])).is_err());
    }

    #[test]
    fn answers_a_client() {
        let folder = std::env::temp_dir().join(format!("rwsm-control-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        listen(&folder, &Current::default()).unwrap();
        let client = qmp::Client::new(folder.join(SOCKETS[0]));
        let why = client.execute(r#"{"execute":"query-status"}"#, std::time::Duration::from_secs(2)).unwrap_err();
        assert!(why.contains("the VM is starting"), "{why}");
        let _ = std::fs::remove_dir_all(folder);
    }
}
