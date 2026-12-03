//! Memory of the engine's processes, without FFI (F-37): `ps` lists the router's process group
//! (children share it, F-23) with RSS, and on macOS `footprint` gives `phys_footprint`, the
//! number to use for memory pressure (F-15). A child is matched to its model by `--port <p>`,
//! which `/models` reports in `status.args`.

use serde::Serialize;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProcMem {
    pub pid: u32,
    pub rss_bytes: u64,
    /// macOS `phys_footprint` (rounded by `footprint` to its display unit). `None` elsewhere or
    /// when the tool fails.
    pub footprint_bytes: Option<u64>,
    /// The process's `--port`, which is how `/models` entries are matched to it.
    #[serde(skip)]
    pub port: Option<u16>,
}

/// Parse `ps -ww -A -o pid=,pgid=,rss=,args=`, keeping processes in group `pgid`.
pub fn parse_ps(out: &str, pgid: u32) -> Vec<ProcMem> {
    out.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let pid: u32 = it.next()?.parse().ok()?;
            let g: u32 = it.next()?.parse().ok()?;
            let rss_kib: u64 = it.next()?.parse().ok()?;
            if g != pgid {
                return None;
            }
            let args: Vec<&str> = it.collect();
            Some(ProcMem {
                pid,
                rss_bytes: rss_kib * 1024,
                footprint_bytes: None,
                port: port_in(&args),
            })
        })
        .collect()
}

/// The value after `--port` in an argument list.
pub fn port_in<S: AsRef<str>>(args: &[S]) -> Option<u16> {
    args.windows(2)
        .find(|w| w[0].as_ref() == "--port")
        .and_then(|w| w[1].as_ref().parse().ok())
        .filter(|p| *p != 0)
}

/// `phys_footprint: 547 MB` from `footprint -p <pid>`. Units are taken as powers of 1024.
pub fn parse_footprint(out: &str) -> Option<u64> {
    let line = out.lines().find_map(|l| l.trim().strip_prefix("phys_footprint:"))?;
    let mut it = line.split_whitespace();
    let n: f64 = it.next()?.parse().ok()?;
    let mult: f64 = match it.next()? {
        "B" => 1.0,
        "KB" => 1024.0,
        "MB" => 1024.0 * 1024.0,
        "GB" => 1024.0 * 1024.0 * 1024.0,
        "TB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((n * mult).round() as u64)
}

async fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let fut = tokio::process::Command::new(cmd).args(args).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(5), fut).await.ok()?.ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Every process in the engine's group, with memory. Empty if `ps` fails.
pub async fn sample(pgid: u32) -> Vec<ProcMem> {
    let Some(out) = run("ps", &["-ww", "-A", "-o", "pid=,pgid=,rss=,args="]).await else {
        return Vec::new();
    };
    let mut procs = parse_ps(&out, pgid);
    if cfg!(target_os = "macos") {
        let fps = futures::future::join_all(procs.iter().map(|p| {
            let pid = p.pid.to_string();
            async move { run("footprint", &["-p", &pid]).await.and_then(|o| parse_footprint(&o)) }
        }))
        .await;
        for (p, f) in procs.iter_mut().zip(fps) {
            p.footprint_bytes = f;
        }
    }
    procs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ps_output() {
        let out = "  100   100  2048 /x/llama-server --host 127.0.0.1 --port 5000 --models-preset /a b/p.ini\n\
                   \x20 101   100 1351152 /x/llama-server --host 127.0.0.1 --log-colors off --port 64295 --alias m\n\
                   \x20 102   100   16 /x/llama-server --port 0 --alias idle\n\
                   \x20 200   200   99 /bin/zsh\n\
                   garbage line\n";
        let p = parse_ps(out, 100);
        assert_eq!(p.len(), 3);
        assert_eq!((p[0].pid, p[0].rss_bytes, p[0].port), (100, 2048 * 1024, Some(5000)));
        assert_eq!((p[1].pid, p[1].port), (101, Some(64295)));
        assert_eq!(p[2].port, None, "port 0 = unloaded");
    }

    #[test]
    fn ports_from_models_args() {
        assert_eq!(
            port_in(&["llama-server", "--port", "62420", "--alias", "m"]),
            Some(62420)
        );
        assert_eq!(port_in(&["--port", "0"]), None);
        assert_eq!(port_in(&["--port"]), None);
        assert_eq!(port_in::<&str>(&[]), None);
    }

    #[test]
    fn footprint_output() {
        let out = "======\nllama-server [11988]: 64-bit    Footprint: 547 MB (16384 bytes per page)\n\
                   ======\n\n    phys_footprint: 547 MB\n    phys_footprint_peak: 600 MB\n";
        assert_eq!(parse_footprint(out), Some(547 * 1024 * 1024));
        assert_eq!(parse_footprint("phys_footprint: 1.5 GB"), Some(1610612736));
        assert_eq!(parse_footprint("phys_footprint: 12 KB"), Some(12 * 1024));
        assert_eq!(parse_footprint("Footprint: 86 MB"), None);
        assert_eq!(parse_footprint("phys_footprint: lots"), None);
    }
}
