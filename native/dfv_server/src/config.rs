//! How the server is started: options, or `DFV_SERVER_...` in the environment, and no
//! file (ENGINE_DESIGN 5.1).

use std::ffi::OsString;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MB: u64 = 1 << 20;
const MILLION: u64 = 1_000_000;

pub const HELP: &str = "\
dfv-server: Deep Field Viewer's engine for other programs, over HTTP.

  dfv-server [OPTIONS]     serve, until it is told to end (SIGTERM, Ctrl+C)
  dfv-server check         ask the server that runs with these options how it is:
                           ends with 0 if it answers, else with 1
  dfv-server --version

Each option can also stand in the environment: --max-body as DFV_SERVER_MAX_BODY.

  --listen ADDRESS:PORT    default 127.0.0.1:8790. Another address than this machine's
                           own needs a token, or --no-token
  --socket PATH            a Unix socket in place of that (mode 0660)
  --token-file PATH        what clients have to send as \"Authorization: Bearer ...\"
                           (or DFV_SERVER_TOKEN; never on the command line)
  --no-token               serve everyone who can reach it
  --max-body SIZE          of a picture that is sent. Default 256M
  --max-pixels N           of a picture that is sent. Default 1000M (million)
  --max-out-pixels N       of a picture that is made. Default 100M
  --timeout SECONDS        for the work on a thumbnail, or on info. Default 60
  --convert-timeout SECONDS    for the work on a convert. Default 300
  --queue-timeout SECONDS  for waiting before that. Default 50
  --memory SIZE            for all pictures at work. Default: three quarters of what
                           the machine, or its container, has
  --jobs N                 pictures at work at once. Default: by processors and memory
  --queue N                pictures that may wait. Default 64
  --connections N          default 128
  --spool SIZE             for all files that wait, on the disk. Default 2G
  --scratch SIZE           of one file that the work puts on the disk. Default 4G
  --spare N                workers that are started ahead. Default 1, or 2 from 8
                           processors on
  --work DIR               where files are put down. Default: $STATE_DIRECTORY, or
                           /var/tmp/dfv-server-<user>
  --allow-weaker-sandbox   run where the system can't lock the workers in as it should
                           (Landlock, seccomp): one picture at a time

SIZE: bytes, or with K, M or G behind it.
";

/// What is compared, and never shown.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    fn new(text: &str) -> Result<Token, String> {
        match text.bytes().all(|b| b.is_ascii_graphic()) && !text.is_empty() {
            true => Ok(Token(text.into())),
            false => Err("The token must be letters, digits and signs, without spaces, and not empty.".into()),
        }
    }

    /// Whether `other` is the same. (It takes as long whichever letter is wrong.)
    pub fn is(&self, other: &str) -> bool {
        let (a, b) = (self.0.as_bytes(), other.as_bytes());
        let differ = a.iter().zip(b).fold(0, |differ, (a, b)| std::hint::black_box(differ | (a ^ b)));
        a.len() == b.len() && differ == 0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("(a token)")
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub listen: SocketAddr,
    /// In place of `listen`.
    pub socket: Option<PathBuf>,
    /// What is in `--token-file`, or `DFV_SERVER_TOKEN`.
    pub token: Option<Token>,
    /// Another address than this machine's own is served without a token.
    pub no_token: bool,
    /// Bytes.
    pub max_body: u64,
    /// Of the picture in the file, and of the one that is made.
    pub max_pixels: u64,
    pub max_out_pixels: u64,
    /// For the work on a thumbnail, and on a `convert`.
    pub timeout: Duration,
    pub convert_timeout: Duration,
    pub queue_timeout: Duration,
    /// Bytes of all bodies that wait.
    pub spool: u64,
    /// Bytes for the pictures of all workers.
    pub memory: u64,
    pub jobs: usize,
    pub queue: usize,
    pub connections: usize,
    /// Bytes of one scratch file.
    pub scratch: u64,
    /// Workers started ahead.
    pub spare: usize,
    pub work: PathBuf,
    /// Where the kernel has no Landlock: serve all the same, one picture at a time
    /// (ENGINE_DESIGN 14).
    pub allow_weaker_sandbox: bool,
}

/// What is there, on the command line and in the environment.
struct Given<'a> {
    args: Vec<(String, Option<OsString>)>,
    var: &'a dyn Fn(&str) -> Option<OsString>,
}

/// The options, and whether they have a value.
const OPTIONS: [(&str, bool); 20] = [
    ("listen", true),
    ("socket", true),
    ("token-file", true),
    ("no-token", false),
    ("max-body", true),
    ("max-pixels", true),
    ("max-out-pixels", true),
    ("timeout", true),
    ("convert-timeout", true),
    ("queue-timeout", true),
    ("spool", true),
    ("memory", true),
    ("jobs", true),
    ("queue", true),
    ("connections", true),
    ("scratch", true),
    ("spare", true),
    ("work", true),
    ("allow-weaker-sandbox", false),
    ("token", true),
];

impl Given<'_> {
    fn read<'a>(args: &[OsString], var: &'a dyn Fn(&str) -> Option<OsString>) -> Result<Given<'a>, String> {
        let mut given = Given { args: Vec::new(), var };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let text = arg.to_str().unwrap_or_default();
            let Some(option) = text.strip_prefix("--") else {
                return Err(format!("\"{}\" is no option. See dfv-server --help.", arg.to_string_lossy()));
            };
            let (name, value) = match option.split_once('=') {
                Some((name, value)) => (name, Some(OsString::from(value))),
                None => (option, None),
            };
            if name == "token" {
                return Err("The token doesn't belong on the command line, where everyone on this machine can read it: --token-file, or DFV_SERVER_TOKEN.".into());
            }
            let Some((_, takes)) = OPTIONS.iter().find(|(n, _)| *n == name) else {
                return Err(format!("There is no option --{name}. See dfv-server --help."));
            };
            if given.args.iter().any(|(n, _)| n == name) {
                return Err(format!("--{name} is there twice."));
            }
            let value = match (takes, value) {
                (true, None) => Some(args.next().ok_or_else(|| format!("--{name} needs a value."))?.clone()),
                (false, Some(_)) => return Err(format!("--{name} has no value.")),
                (_, value) => value,
            };
            given.args.push((name.into(), value));
        }
        Ok(given)
    }

    fn env(name: &str) -> String {
        format!("DFV_SERVER_{}", name.to_ascii_uppercase().replace('-', "_"))
    }

    /// The value of `name` and what it was called where it stood.
    fn value(&self, name: &str) -> Option<(OsString, String)> {
        debug_assert!(OPTIONS.iter().any(|(n, _)| *n == name));
        if let Some((_, value)) = self.args.iter().find(|(n, _)| n == name) {
            return Some((value.clone().unwrap_or_default(), format!("--{name}")));
        }
        let env = Given::env(name);
        // (Empty is as good as not there: `-e DFV_SERVER_JOBS=`.)
        (self.var)(&env).filter(|value| !value.is_empty()).map(|value| (value, env))
    }

    fn flag(&self, name: &str) -> Result<bool, String> {
        match self.value(name) {
            None => Ok(false),
            Some((value, what)) => match value.to_str() {
                Some("" | "1" | "true" | "yes") => Ok(true),
                Some("0" | "false" | "no") => Ok(false),
                _ => Err(format!("{what}: 1 or 0.")),
            },
        }
    }

    /// A whole number in `range`, whose `units` may stand behind it.
    fn number(&self, name: &str, units: &[(&str, u64)], range: std::ops::RangeInclusive<u64>) -> Result<Option<u64>, String> {
        let Some((value, what)) = self.value(name) else { return Ok(None) };
        let text = value.to_string_lossy().to_ascii_uppercase();
        let digits = text.trim_end_matches(|c: char| !c.is_ascii_digit());
        let unit = text[digits.len()..].trim();
        let times = if unit.is_empty() { Some(1) } else { units.iter().find(|(name, _)| *name == unit).map(|(_, times)| *times) };
        let number = digits.bytes().all(|b| b.is_ascii_digit()).then(|| digits.parse::<u64>().ok()).flatten();
        match number.zip(times).and_then(|(number, times)| number.checked_mul(times)).filter(|n| range.contains(n)) {
            Some(n) => Ok(Some(n)),
            None => Err(format!("{what}: \"{}\" is no number from {} to {}.", value.to_string_lossy(), range.start(), range.end())),
        }
    }
}

const BYTES: &[(&str, u64)] = &[("K", 1 << 10), ("KB", 1 << 10), ("M", MB), ("MB", MB), ("G", 1 << 30), ("GB", 1 << 30), ("T", 1 << 40), ("TB", 1 << 40)];
const PIXELS: &[(&str, u64)] = &[("M", MILLION), ("MP", MILLION), ("G", 1000 * MILLION)];
/// As good as no limit.
const ANY: u64 = 1 << 50;

impl Config {
    /// From the command line and the environment; else what is to be told.
    pub fn read(args: &[OsString], var: &dyn Fn(&str) -> Option<OsString>) -> Result<Config, String> {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        Config::on(args, var, cpus, memory())
    }

    /// As `read`, on a machine with `cpus` processors and `memory` bytes.
    fn on(args: &[OsString], var: &dyn Fn(&str) -> Option<OsString>, cpus: usize, memory: u64) -> Result<Config, String> {
        let given = Given::read(args, var)?;
        let bytes = |name, default, least| Ok::<u64, String>(given.number(name, BYTES, least..=ANY)?.unwrap_or(default));
        let pixels = |name, default| Ok::<u64, String>(given.number(name, PIXELS, 1..=ANY)?.unwrap_or(default));
        let seconds = |name, default| Ok::<Duration, String>(Duration::from_secs(given.number(name, &[("S", 1)], 1..=86_400)?.unwrap_or(default)));
        let count = |name, default: usize, least| Ok::<usize, String>(given.number(name, &[], least..=10_000)?.map_or(default, |n| n as usize));

        let listen = match given.value("listen") {
            None => SocketAddr::from(([127, 0, 0, 1], 8790)),
            Some((value, what)) => {
                let text = value.to_string_lossy();
                text.parse().map_err(|_| format!("{what}: \"{text}\" is no address with a port, as 127.0.0.1:8790 or [::1]:8790."))?
            }
        };
        let socket = given.value("socket").map(|(value, _)| PathBuf::from(value));
        let no_token = given.flag("no-token")?;
        let token = match given.value("token-file") {
            Some((path, _)) => {
                let text = std::fs::read_to_string(&path).map_err(|e| format!("The token can't be read from {}: {e}", Path::new(&path).display()))?;
                Some(Token::new(text.trim())?)
            }
            None => given.value("token").map(|(value, _)| Token::new(value.to_str().unwrap_or_default())).transpose()?,
        };
        if no_token && token.is_some() {
            return Err("There is a token, and --no-token. Which of them?".into());
        }
        if token.is_none() && !no_token && socket.is_none() && !listen.ip().is_loopback() {
            return Err(format!(
                "{listen} can be reached from other machines, so a token is needed: --token-file, or DFV_SERVER_TOKEN. \
                 (Or --no-token, if whoever reaches it may use it.)"
            ));
        }
        let memory = bytes("memory", memory / 4 * 3, 128 * MB)?;
        let jobs = (memory.saturating_sub(96 * MB) / (192 * MB)).clamp(1, cpus.max(1) as u64) as usize;
        let allow_weaker_sandbox = given.flag("allow-weaker-sandbox")?;
        let work = match given.value("work") {
            Some((value, _)) => value.into(),
            // (systemd names several with ":" between them.)
            None => match var("STATE_DIRECTORY").filter(|value| !value.is_empty()) {
                Some(value) => value.to_str().and_then(|all| all.split(':').next()).map_or_else(|| value.clone().into(), PathBuf::from),
                // SAFETY: it only asks.
                None => format!("/var/tmp/dfv-server-{}", unsafe { libc::geteuid() }).into(),
            },
        };
        if !work.is_absolute() {
            return Err(format!("--work: {} is not a whole path, from \"/\" on.", work.display()));
        }
        Ok(Config {
            listen,
            socket,
            token,
            no_token,
            max_body: bytes("max-body", 256 * MB, 1)?,
            max_pixels: pixels("max-pixels", 1000 * MILLION)?,
            max_out_pixels: pixels("max-out-pixels", 100 * MILLION)?,
            timeout: seconds("timeout", 60)?,
            convert_timeout: seconds("convert-timeout", 300)?,
            queue_timeout: seconds("queue-timeout", 50)?,
            spool: bytes("spool", 2048 * MB, 1)?,
            memory,
            jobs: count("jobs", jobs, 1)?,
            queue: count("queue", 64, 1)?,
            connections: count("connections", 128, 1)?,
            scratch: bytes("scratch", 4096 * MB, MB)?,
            spare: count("spare", if cpus >= 8 { 2 } else { 1 }, 0)?,
            work,
            allow_weaker_sandbox,
        })
    }
}

/// The memory of this machine, or of the container if that has less.
fn memory() -> u64 {
    // SAFETY: both only ask.
    let (pages, page) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
    let machine = if pages > 0 && page > 0 { pages as u64 * page as u64 } else { 1024 * MB };
    let groups = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    container(&groups, Path::new("/sys/fs/cgroup")).map_or(machine, |limit| limit.min(machine))
}

/// The least that the control groups `groups` (/proc/self/cgroup) and those above them
/// leave, under `root`.
fn container(groups: &str, root: &Path) -> Option<u64> {
    let mut least = None;
    for line in groups.lines() {
        let mut parts = line.splitn(3, ':').skip(1);
        let (Some(kinds), Some(path)) = (parts.next(), parts.next()) else { continue };
        let (root, file) = match kinds {
            "" => (root.to_path_buf(), "memory.max"),
            _ if kinds.split(',').any(|kind| kind == "memory") => (root.join("memory"), "memory.limit_in_bytes"),
            _ => continue,
        };
        // (Inside a container the path may be the machine's, and only the root is there.)
        for group in Path::new(path.trim_start_matches('/')).ancestors() {
            let limit = std::fs::read_to_string(root.join(group).join(file)).ok().and_then(|text| text.trim().parse::<u64>().ok());
            least = least.into_iter().chain(limit).min();
        }
    }
    least
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(args: &str, env: &[(&str, &str)], cpus: usize, mb: u64) -> Result<Config, String> {
        let args: Vec<OsString> = args.split_whitespace().map(OsString::from).collect();
        let var = |name: &str| env.iter().find(|(n, _)| *n == name).map(|(_, value)| OsString::from(value));
        Config::on(&args, &var, cpus, mb * MB)
    }

    #[test]
    fn defaults() {
        let c = with("", &[], 2, 2048).unwrap();
        assert_eq!((c.listen.to_string().as_str(), c.socket, c.token.is_none(), c.no_token), ("127.0.0.1:8790", None, true, false));
        assert_eq!((c.max_body, c.max_pixels, c.max_out_pixels), (256 * MB, 1_000_000_000, 100_000_000));
        assert_eq!((c.timeout.as_secs(), c.convert_timeout.as_secs(), c.queue_timeout.as_secs()), (60, 300, 50));
        assert_eq!((c.memory, c.jobs, c.queue, c.connections, c.spare), (1536 * MB, 2, 64, 128, 1));
        assert!(c.work.to_str().unwrap().starts_with("/var/tmp/dfv-server-"));
        let jobs = |cpus, mb| with("", &[], cpus, mb).unwrap().jobs;
        assert_eq!((jobs(4, 512), jobs(4, 2048), jobs(32, 65536), jobs(1, 65536), jobs(8, 64)), (1, 4, 32, 1, 1));
        assert_eq!(with("", &[], 8, 2048).unwrap().spare, 2);
    }

    #[test]
    fn from_both() {
        let env = [("DFV_SERVER_MAX_BODY", "7"), ("DFV_SERVER_JOBS", "3"), ("DFV_SERVER_SPARE", ""), ("DFV_SERVER_NO_TOKEN", "true"), ("STATE_DIRECTORY", "/a:/b")];
        let c = with("--max-body 5K --max-pixels=2M --timeout 7 --socket /run/a.sock --spool 1gb", &env, 2, 2048).unwrap();
        assert_eq!((c.max_body, c.max_pixels, c.timeout.as_secs(), c.jobs, c.spare, c.spool), (5120, 2_000_000, 7, 3, 1, 1 << 30));
        assert_eq!((c.no_token, c.socket.unwrap(), c.work), (true, "/run/a.sock".into(), "/a".into()));
    }

    #[test]
    fn refused() {
        for args in [
            "serve", "--nonsense", "--jobs", "--jobs 0", "--jobs two", "--jobs 2 --jobs 3", "--jobs -1", "--jobs 1.5", "--max-body 5X", "--max-body M", "--max-body 99999999999T",
            "--timeout 0", "--timeout 99999999", "--no-token=1", "--listen localhost:80", "--listen 127.0.0.1", "--token secret", "--token=secret", "--work here", "--memory 5M",
            "--token-file /nonexistent",
        ] {
            let why = with(args, &[], 2, 2048).unwrap_err();
            assert!(!why.contains("secret"), "{why}");
        }
        assert!(with("", &[("DFV_SERVER_JOBS", "x")], 2, 2048).unwrap_err().contains("DFV_SERVER_JOBS"));
        assert!(with("", &[("DFV_SERVER_NO_TOKEN", "maybe")], 2, 2048).is_err());
    }

    /// Nobody from outside without a token, unless that is said.
    #[test]
    fn who_is_let_in() {
        let token = [("DFV_SERVER_TOKEN", "abc")];
        for open in ["0.0.0.0:80", "[::]:80", "10.0.0.5:80", "[2001:db8::1]:80"] {
            let listen = format!("--listen {open}");
            assert!(with(&listen, &[], 2, 2048).is_err(), "{open}");
            assert!(with(&listen, &[("DFV_SERVER_TOKEN", "")], 2, 2048).is_err(), "{open}");
            assert!(with(&listen, &token, 2, 2048).is_ok() && with(&format!("{listen} --no-token"), &[], 2, 2048).is_ok(), "{open}");
        }
        assert!(with("--listen [::1]:80", &[], 2, 2048).is_ok() && with("--listen 127.0.0.2:80", &[], 2, 2048).is_ok());
        assert!(with("--no-token", &token, 2, 2048).is_err() && with("", &[("DFV_SERVER_TOKEN", "a b")], 2, 2048).is_err());
        let c = with("", &token, 2, 2048).unwrap();
        assert!(!format!("{c:?}").contains("abc"));
        let token = c.token.unwrap();
        assert!(token.is("abc") && !["", "ab", "abd", "abcd", "ABC"].iter().any(|other| token.is(other)));
    }

    #[test]
    fn memory_of_a_container() {
        let root = std::env::temp_dir().join(format!("dfv-cgroup-{}", std::process::id()));
        let put = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        put("a/memory.max", "1000\n");
        put("a/b/memory.max", "max\n");
        put("memory/c/memory.limit_in_bytes", "500\n");
        put("memory/memory.limit_in_bytes", "9223372036854771712\n");
        assert_eq!(container("0::/a/b\n", &root), Some(1000), "what is above it counts");
        assert_eq!(container("0::/x\n", &root), None);
        assert_eq!(container("5:cpu,cpuacct:/a\n4:memory:/c\n", &root), Some(500));
        assert_eq!(container("", &root), None);
        std::fs::remove_dir_all(root).unwrap();
        assert!(memory() > 64 * MB);
    }
}
