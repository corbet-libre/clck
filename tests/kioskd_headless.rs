//! End to end on a THROWAWAY headless compositor (skipped unless `scroll` (or `sway`) and `grim` are installed): `clck kioskd`
//! shows the overlay on the kiosk output on `kiosk on` and removes it on `kiosk off`, and a Netpbm PAM image written to its
//! live socket appears on the output (scaled to fit when its size differs, 1:1 when it matches), seen in screenshots of the
//! output. The compositor gets its own `$XDG_RUNTIME_DIR`, so it can never reach a live session's sockets.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn have(bin: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join(bin))
            .find(|f| f.is_file())
    })
}

struct Guard(Vec<Child>, PathBuf);
impl Drop for Guard {
    fn drop(&mut self) {
        for c in &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn wait(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(15) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

/// A PPM screenshot's width and pixel data: "P6\nW H\n255\n", then the pixels.
fn ppm(path: &Path) -> (usize, Vec<u8>) {
    let d = std::fs::read(path).unwrap();
    let mut nl = 0;
    let mut at = 0;
    for (i, b) in d.iter().enumerate() {
        if *b == b'\n' {
            nl += 1;
            if nl == 3 {
                at = i + 1;
                break;
            }
        }
    }
    let head = String::from_utf8_lossy(&d[..at]).into_owned();
    let width = head
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (width, d[at..].to_vec())
}

/// Non-zero bytes of a PPM screenshot's pixel data.
fn painted(path: &Path) -> usize {
    ppm(path).1.iter().filter(|b| **b != 0).count()
}

/// One pixel of a PPM screenshot.
fn pixel(path: &Path, x: usize, y: usize) -> [u8; 3] {
    let (width, px) = ppm(path);
    let i = (y * width + x) * 3;
    px[i..i + 3].try_into().unwrap()
}

/// One Netpbm PAM image of a single straight-alpha colour.
fn pam(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut v = format!(
        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
    )
    .into_bytes();
    for _ in 0..width * height {
        v.extend_from_slice(&rgba);
    }
    v
}

/// A throwaway headless compositor (outputs HEADLESS-1, the kiosk output, and HEADLESS-2, both 640x360) and `clck kioskd`
/// on it, in a private `$XDG_RUNTIME_DIR`. `None` (skipped) without scroll/sway and grim.
struct Session {
    guard: Guard,
    rt: PathBuf,
    cfg: PathBuf,
    display: &'static str,
}

impl Session {
    fn start(tag: &str) -> Option<Session> {
        let Some(compositor) = have("scroll").or_else(|| have("sway")) else {
            eprintln!("no scroll/sway: skipped");
            return None;
        };
        if have("grim").is_none() {
            eprintln!("no grim: skipped");
            return None;
        }
        let rt = std::env::temp_dir().join(format!("clck-kioskd-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&rt).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&rt, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let cfg = rt.join("config");
        std::fs::create_dir_all(cfg.join("clck")).unwrap();
        std::fs::write(
            cfg.join("clck/config.json"),
            format!(
                r#"{{"kiosk_outputs":["HEADLESS-1"],"control_socket_path":"{0}/clck-control.sock","live_socket_path":"{0}/clck-live.sock","socket_path":"{0}/locker.sock"}}"#,
                rt.display()
            ),
        )
        .unwrap();
        std::fs::write(
            cfg.join("compositor.conf"),
            "output HEADLESS-1 mode 640x360 pos 0 0\noutput HEADLESS-2 mode 640x360 pos 640 0\n",
        )
        .unwrap();
        let mut s = Session {
            guard: Guard(Vec::new(), rt.clone()),
            rt,
            cfg,
            display: "wayland-0",
        };
        let mut comp = Command::new(compositor);
        comp.arg("-c").arg(s.cfg.join("compositor.conf"));
        comp.env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WLR_RENDERER", "pixman")
            .env("WLR_HEADLESS_OUTPUTS", "2");
        // Its own process group: the compositor may run under a wrapper (dbus-run-session), and the stall test stops the
        // whole group.
        std::os::unix::process::CommandExt::process_group(&mut comp, 0);
        s.env(&mut comp);
        s.guard.0.push(comp.spawn().unwrap());
        let rt = s.rt.clone();
        wait("the compositor's socket", || {
            rt.join("wayland-1").exists() || rt.join("wayland-0").exists()
        });
        if rt.join("wayland-1").exists() {
            s.display = "wayland-1";
        }
        let mut kd = Command::new(env!("CARGO_BIN_EXE_clck"));
        kd.arg("kioskd");
        s.env(&mut kd);
        kd.env("WAYLAND_DISPLAY", s.display);
        s.guard.0.push(kd.spawn().unwrap());
        wait("the control socket", || {
            rt.join("clck-control.sock").exists()
        });
        Some(s)
    }

    fn env(&self, c: &mut Command) {
        c.env("XDG_RUNTIME_DIR", &self.rt)
            .env("XDG_CONFIG_HOME", &self.cfg)
            .env_remove("SWAYSOCK")
            .env_remove("I3SOCK")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    }

    /// The compositor's process group (it and any wrapper around it).
    fn compositor_group(&self) -> u32 {
        self.guard.0[0].id()
    }

    fn kioskd_pid(&self) -> u32 {
        self.guard.0[1].id()
    }

    /// `clck kiosk <arg>`: whether it succeeded, and its reply.
    fn kiosk(&self, arg: &str) -> (bool, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_clck"));
        c.args(["kiosk", arg]);
        self.env(&mut c);
        c.env("WAYLAND_DISPLAY", self.display)
            .stdout(Stdio::piped());
        let o = c.output().unwrap();
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
        )
    }

    fn shot(&self, name: &str, output: &str) -> PathBuf {
        let f = self.rt.join(format!("{name}.ppm"));
        let mut g = Command::new("grim");
        g.args(["-t", "ppm", "-o", output]).arg(&f);
        self.env(&mut g);
        g.env("WAYLAND_DISPLAY", self.display);
        assert!(g.status().unwrap().success(), "grim {name}");
        f
    }
}

impl Drop for Session {
    /// The whole compositor group goes, a stopped one too (a failed stall test must not leave a stopped compositor
    /// behind under its wrapper).
    fn drop(&mut self) {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", self.compositor_group())])
            .stderr(Stdio::null())
            .status();
    }
}

#[test]
fn kiosk_on_draws_the_overlay_and_off_removes_it() {
    let Some(session) = Session::start("e2e") else {
        return;
    };
    let rt = session.rt.clone();
    let kiosk = |arg: &str| session.kiosk(arg);
    let shot = |name: &str, output: &str| painted(&session.shot(name, output));

    let (ok, out) = kiosk("status");
    assert!(ok && out.contains(r#""kiosk":"off""#), "{out}");
    assert_eq!(
        shot("a1", "HEADLESS-1"),
        0,
        "nothing painted before the command"
    );
    assert_eq!(shot("a2", "HEADLESS-2"), 0);
    let (ok, out) = kiosk("on");
    assert!(
        ok && out.contains(r#""kiosk":"on""#) && out.contains(r#"["HEADLESS-1"]"#),
        "only the named output: {out}"
    );
    wait("the overlay", || shot("b1", "HEADLESS-1") > 0);
    assert_eq!(
        shot("b2", "HEADLESS-2"),
        0,
        "an output that is not a kiosk output stays untouched"
    );

    // A frame client: no greeting to read, it just writes images. 320x90 onto the 640x360 output is scaled by 2 to a
    // 640x180 band centred vertically (rows 90..270), black above and below.
    let mut client = UnixStream::connect(rt.join("clck-live.sock")).unwrap();
    client.write_all(&pam(320, 90, [255, 0, 0, 255])).unwrap();
    let at = |name: &str, x: usize, y: usize| -> [u8; 3] {
        shot(name, "HEADLESS-1");
        pixel(&rt.join(format!("{name}.ppm")), x, y)
    };
    wait("the scaled frame", || at("s1", 320, 180) == [255, 0, 0]);
    assert_eq!(at("s2", 320, 20), [0, 0, 0], "black above the fitted frame");
    assert_eq!(
        at("s3", 320, 340),
        [0, 0, 0],
        "black below the fitted frame"
    );
    assert_eq!(
        at("s4", 0, 91),
        [255, 0, 0],
        "the band reaches the left edge"
    );
    assert_eq!(at("s5", 639, 268), [255, 0, 0], "and the right edge");
    // The output's own size is shown 1:1, edge to edge.
    client.write_all(&pam(640, 360, [0, 0, 255, 255])).unwrap();
    wait("the 1:1 frame", || at("o1", 0, 0) == [0, 0, 255]);
    assert_eq!(at("o2", 639, 359), [0, 0, 255]);
    assert_eq!(shot("o3", "HEADLESS-2"), 0, "never on another output");
    let (ok, out) = kiosk("off");
    assert!(ok && out.contains(r#""kiosk":"off""#), "{out}");
    wait("the overlay to go", || shot("c1", "HEADLESS-1") == 0);
    drop(session);
}

/// The bytes of a process's `wl_shm` pools: the sizes of its memfds.
fn shm_pool_bytes(pid: u32) -> u64 {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .filter_map(|e| {
            let e = e.ok()?;
            let target = std::fs::read_link(e.path()).ok()?;
            target
                .to_string_lossy()
                .starts_with("/memfd:")
                .then(|| std::fs::metadata(e.path()).ok().map(|m| m.len()))
                .flatten()
        })
        .sum()
}

fn signal_group(pgid: u32, sig: &str) {
    assert!(Command::new("kill")
        .args([sig, "--", &format!("-{pgid}")])
        .status()
        .unwrap()
        .success());
}

/// A compositor that releases no buffer (here: stopped) must not make the daemon allocate a new one per repaint. Before the
/// bound, every 1 s tick and every streamed frame took a fresh surface-sized slot that only the compositor's release
/// freed, and the pool's memfd only grows: 10.65 GiB of shared memory on srv after a stall (2026-12-08). Now the kiosk
/// surface holds at most two buffers, and it repaints with the newest frame once the compositor runs again.
#[test]
fn a_stalled_compositor_does_not_grow_the_buffer_pool() {
    let Some(session) = Session::start("stall") else {
        return;
    };
    let (ok, out) = session.kiosk("on");
    assert!(ok && out.contains(r#""kiosk":"on""#), "{out}");
    wait("the overlay", || {
        painted(&session.shot("before", "HEADLESS-1")) > 0
    });
    let buffer = 640 * 360 * 4;
    let kd = session.kioskd_pid();
    assert!(shm_pool_bytes(kd) <= 2 * buffer);

    let mut client = UnixStream::connect(session.rt.join("clck-live.sock")).unwrap();
    signal_group(session.compositor_group(), "-STOP");
    // Five clock ticks and twenty frames, none of them released while the compositor is stopped.
    for i in 0..20u8 {
        client
            .write_all(&pam(640, 360, [i * 10, 200, 0, 255]))
            .unwrap();
        std::thread::sleep(Duration::from_millis(250));
    }
    let held = shm_pool_bytes(kd);
    signal_group(session.compositor_group(), "-CONT");
    assert!(
        held <= 2 * buffer,
        "the pool grew to {held} bytes while the compositor held the buffers (two are {})",
        2 * buffer
    );

    client.write_all(&pam(640, 360, [0, 0, 255, 255])).unwrap();
    wait("the newest frame after the stall", || {
        pixel(&session.shot("after", "HEADLESS-1"), 320, 180) == [0, 0, 255]
    });
    assert!(shm_pool_bytes(kd) <= 2 * buffer);
    let (ok, out) = session.kiosk("off");
    assert!(ok && out.contains(r#""kiosk":"off""#), "{out}");
    wait("the pool to be returned while off", || {
        shm_pool_bytes(kd) == 0
    });
}
