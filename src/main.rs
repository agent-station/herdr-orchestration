//! horch: a thin lead/worker orchestration layer for coding agents on herdr.
//!
//! All state is plain files under $HORCH_STATE (default ~/.local/state/horch):
//!
//!   runs/<run>/run.json            objective, lead_pane, tag, depth, parent{run,task}, closed
//!   runs/<run>/tasks/<id>.json     status, deps, failures, attempts[], seen_working, child("host:run")
//!   runs/<run>/tasks/<id>.spec.md  the spec handed to the worker
//!   runs/<run>/mail/{new,cur}      the lead's mailbox (maildir style)
//!   runs/<run>/outbox/<id>/        messages for a worker, delivered when it is idle
//!   remote/{runs,panes}/           on a worker machine: which machine leads this run/pane

mod composer;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BREAKER: u32 = 3;
const CANCEL_NOTICE: &str = "[horch] Your lead cancelled this task. Stop working on it, stop any background commands you started, and do not run horch commands for it.";
const PLUGIN_ID: &str = "agent-station.horch";

// ---------- configuration ----------

struct Cfg {
    state: PathBuf,
    runs: PathBuf,
    remote: PathBuf,
    herdr: String,
    me: PathBuf,
    max_depth: u32,
    max_active: usize,
    /// This machine's name as other machines reach it over ssh (and as its herdr machine label).
    host: String,
    worktree_cmd: String,
    /// Extra exports for commands run on another machine over ssh, e.g. "GH_CONFIG_DIR=~/.config/gh-work".
    remote_env: String,
}

fn cfg() -> &'static Cfg {
    static CFG: OnceLock<Cfg> = OnceLock::new();
    CFG.get_or_init(|| {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let state = expand(&env("HORCH_STATE").unwrap_or_else(|| "~/.local/state/horch".into()));
        let num = |k: &str, d: u32| {
            env(k)
                .map(|v| {
                    v.parse()
                        .unwrap_or_else(|_| die(&format!("{k} must be a number")))
                })
                .unwrap_or(d)
        };
        Cfg {
            runs: state.join("runs"),
            remote: state.join("remote"),
            state,
            herdr: env("HERDR_BIN_PATH").unwrap_or_else(|| "herdr".into()),
            me: std::env::current_exe()
                .and_then(fs::canonicalize)
                .unwrap_or_else(|_| "horch".into()),
            max_depth: num("HORCH_MAX_DEPTH", 3),
            max_active: num("HORCH_MAX_ACTIVE", 4) as usize,
            host: env("HORCH_HOST").unwrap_or_else(short_hostname),
            worktree_cmd: env("HORCH_WORKTREE_CMD").unwrap_or_default(),
            remote_env: env("HORCH_REMOTE_ENV").unwrap_or_default(),
        }
    })
}

fn expand(p: &str) -> PathBuf {
    match (p.strip_prefix("~"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) if rest.is_empty() || rest.starts_with('/') => {
            PathBuf::from(home + rest)
        }
        _ => PathBuf::from(p),
    }
}

fn short_hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: buf is a valid writable buffer of the given length.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return "localhost".into();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let name = String::from_utf8_lossy(&buf[..end]);
    name.split('.').next().unwrap_or("localhost").to_string()
}

fn die(msg: &str) -> ! {
    eprintln!("horch: {msg}");
    exit(1)
}

fn strftime(fmt: &str) -> String {
    // SAFETY: localtime_r writes into tm; strftime writes at most buf.len() bytes into buf.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        let mut buf = [0u8; 64];
        let cfmt = std::ffi::CString::new(fmt).unwrap();
        let n = libc::strftime(
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            cfmt.as_ptr(),
            &tm,
        );
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

fn now() -> String {
    strftime("%Y-%m-%dT%H:%M:%S")
}

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn random_tag() -> String {
    const ALPHA: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let n = std::hash::RandomState::new().build_hasher().finish() as usize;
    (0..3)
        .map(|i| ALPHA[(n >> (i * 8)) % ALPHA.len()] as char)
        .collect()
}

fn valid_task_id(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some('a'..='z'))
        && s.len() <= 28
        && cs.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '-'))
}

// ---------- domain ----------

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
enum Status {
    Pending,
    Ready,
    Running,
    Waiting,
    Managing,
    Completed,
    Failed,
    Cancelled,
}

impl Status {
    /// Counts against HORCH_MAX_ACTIVE.
    fn active(self) -> bool {
        matches!(self, Status::Running | Status::Waiting | Status::Managing)
    }
    fn settled(self) -> bool {
        matches!(self, Status::Completed | Status::Failed | Status::Cancelled)
    }
    /// Not yet settled and already eligible to run: blocks a sub-lead from reporting.
    fn open(self) -> bool {
        self.active() || self == Status::Ready
    }
    fn as_str(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Ready => "ready",
            Status::Running => "running",
            Status::Waiting => "waiting",
            Status::Managing => "managing",
            Status::Completed => "completed",
            Status::Failed => "failed",
            Status::Cancelled => "cancelled",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
struct Parent {
    run: String,
    task: String,
}

fn untagged() -> String {
    "x".into()
}

#[derive(Serialize, Deserialize)]
struct Run {
    id: String,
    objective: String,
    lead_pane: String,
    #[serde(default)]
    lead_machine: String,
    /// Suffix of worker agent names; runs from before tags existed read as "x".
    #[serde(default = "untagged")]
    tag: String,
    #[serde(default)]
    depth: u32,
    #[serde(default)]
    parent: Option<Parent>,
    #[serde(default)]
    closed: bool,
    #[serde(default)]
    stall_notified: bool,
    #[serde(default)]
    nudge_worker: bool,
    #[serde(default)]
    created: String,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Attempt {
    n: u32,
    agent: String,
    kind: String,
    /// herdr machine label as seen from the lead; "" is the lead's own machine.
    machine: String,
    pane: String,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<String>,
    branch: String,
    started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cleaned: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Task {
    id: String,
    status: Status,
    #[serde(default)]
    deps: Vec<String>,
    #[serde(default)]
    failures: u32,
    #[serde(default)]
    attempts: Vec<Attempt>,
    #[serde(default)]
    seen_working: bool,
    #[serde(default)]
    nudged: bool,
    #[serde(default)]
    blocked_notified: bool,
    /// "host:run" of the sub-run this task leads.
    #[serde(default)]
    child: Option<String>,
    #[serde(default)]
    created: String,
}

#[derive(Serialize, Deserialize)]
struct Mail {
    #[serde(rename = "type")]
    typ: String,
    task: String,
    from: String,
    at: String,
    body: String,
}

// ---------- storage ----------

fn rj<T: DeserializeOwned>(p: &Path) -> Option<T> {
    serde_json::from_str(&fs::read_to_string(p).ok()?).ok()
}

fn wj<T: Serialize>(p: &Path, v: &T) {
    let tmp = p.with_extension("json.tmp");
    let s = serde_json::to_string_pretty(v).expect("serializable");
    fs::write(&tmp, s)
        .and_then(|_| fs::rename(&tmp, p))
        .unwrap_or_else(|e| die(&format!("write {}: {e}", p.display())));
}

fn ls(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(d)
        .map(|it| {
            it.filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn read_text(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_else(|e| die(&format!("read {}: {e}", p.display())))
}

/// A run directory on this machine.
struct RunDir(PathBuf);

impl RunDir {
    fn open(run: &str) -> RunDir {
        let d = cfg().runs.join(run);
        if !d.is_dir() {
            die(&format!("no run '{run}'"));
        }
        RunDir(d)
    }
    fn meta(&self) -> Run {
        rj(&self.0.join("run.json"))
            .unwrap_or_else(|| die(&format!("bad run.json in {}", self.0.display())))
    }
    fn save_meta(&self, m: &Run) {
        wj(&self.0.join("run.json"), m)
    }
    /// Exclusive lock on this run; released when the guard drops.
    fn lock(&self) -> File {
        let f = File::create(self.0.join(".lock")).unwrap_or_else(|e| die(&format!("lock: {e}")));
        f.lock().unwrap_or_else(|e| die(&format!("lock: {e}")));
        f
    }
    fn task_path(&self, tid: &str) -> PathBuf {
        self.0.join("tasks").join(format!("{tid}.json"))
    }
    fn spec_path(&self, tid: &str) -> PathBuf {
        self.0.join("tasks").join(format!("{tid}.spec.md"))
    }
    fn task(&self, tid: &str) -> Task {
        let p = self.task_path(tid);
        if !p.exists() {
            die(&format!("no task '{tid}'"));
        }
        rj(&p).unwrap_or_else(|| die(&format!("bad task file {}", p.display())))
    }
    fn save(&self, t: &Task) {
        wj(&self.task_path(&t.id), t)
    }
    fn tasks(&self) -> Vec<Task> {
        let td = self.0.join("tasks");
        ls(&td)
            .iter()
            .filter(|n| n.ends_with(".json"))
            .filter_map(|n| rj(&td.join(n)))
            .collect()
    }
    fn new_mail(&self) -> Vec<String> {
        ls(&self.0.join("mail/new"))
    }
    fn outbox(&self, tid: &str) -> PathBuf {
        self.0.join("outbox").join(tid)
    }

    /// Move pending tasks whose deps are all completed to ready. Returns the promoted ids.
    fn promote(&self) -> Vec<String> {
        let tasks = self.tasks();
        let done = |id: &String| {
            tasks
                .iter()
                .any(|t| &t.id == id && t.status == Status::Completed)
        };
        let mut up = vec![];
        for t in &tasks {
            if t.status == Status::Pending && t.deps.iter().all(done) {
                let mut t2 = self.task(&t.id);
                t2.status = Status::Ready;
                self.save(&t2);
                up.push(t.id.clone());
            }
        }
        up
    }
}

/// Open runs on this machine whose parent is (run, tid).
fn child_runs(run: &str, tid: &str) -> Vec<RunDir> {
    let want = Parent {
        run: run.into(),
        task: tid.into(),
    };
    ls(&cfg().runs)
        .into_iter()
        .filter_map(|r| {
            let d = RunDir(cfg().runs.join(&r));
            let m: Run = rj(&d.0.join("run.json"))?;
            (m.parent.as_ref() == Some(&want) && !m.closed).then_some(d)
        })
        .collect()
}

fn current_run(arg: Option<String>) -> String {
    if let Some(r) = arg {
        return r;
    }
    if let Ok(r) = std::env::var("HORCH_RUN")
        && !r.is_empty()
    {
        return r;
    }
    // There can be several leads. Prefer the newest run this pane leads.
    if let Ok(pane) = std::env::var("HERDR_PANE_ID") {
        let mine: Vec<String> = ls(&cfg().runs)
            .into_iter()
            .filter(|r| {
                rj::<Run>(&cfg().runs.join(r).join("run.json")).is_some_and(|m| m.lead_pane == pane)
            })
            .collect();
        if let Some(r) = mine.last() {
            return r.clone();
        }
    }
    if let Ok(s) = fs::read_to_string(cfg().state.join("current")) {
        return s.trim().to_string();
    }
    die("which run? pass --run or start with horch init")
}

// ---------- processes, herdr and other machines ----------

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    fn ok(&self) -> bool {
        self.code == 0
    }
    fn both(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

fn run(mut cmd: Command, input: Option<&str>) -> Out {
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Out {
                code: 127,
                stdout: String::new(),
                stderr: format!("{:?}: {e}", cmd.get_program()),
            };
        }
    };
    if let (Some(s), Some(mut stdin)) = (input, child.stdin.take()) {
        let _ = stdin.write_all(s.as_bytes());
    }
    let o = child.wait_with_output().expect("wait");
    Out {
        code: o.status.code().unwrap_or(1),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

fn hx(machine: &str, args: &[&str]) -> Out {
    let mut c = Command::new(&cfg().herdr);
    if !machine.is_empty() {
        c.args(["--machine", machine]);
    }
    c.args(args);
    run(c, None)
}

fn json_at<'a>(v: &'a serde_json::Value, path: &[&str]) -> Option<&'a serde_json::Value> {
    path.iter().try_fold(v, |v, k| v.get(k))
}

/// (agent_status, agent kind) of a pane or agent name, or None if herdr does not know it.
fn agent_info(machine: &str, target: &str) -> (Option<String>, Option<String>) {
    let r = hx(machine, &["agent", "get", target]);
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&r.stdout) else {
        return (None, None);
    };
    let Some(a) = json_at(&v, &["result", "agent"]) else {
        return (None, None);
    };
    let s = |k: &str| a.get(k).and_then(|x| x.as_str()).map(String::from);
    (s("agent_status"), s("agent"))
}

fn agent_status(machine: &str, target: &str) -> String {
    agent_info(machine, target)
        .0
        .unwrap_or_else(|| "unknown".into())
}

fn ready_for_input(st: &str) -> bool {
    st == "idle" || st == "done"
}

#[derive(PartialEq, Eq)]
enum Delivery {
    Sent,
    Held,
    Failed,
}

fn empty_composer(machine: &str, target: &str, kind: &str) -> bool {
    let screen = hx(
        machine,
        &[
            "agent", "read", target, "--source", "visible", "--format", "ansi",
        ],
    );
    screen.ok() && composer::empty(kind, &screen.stdout)
}

/// The bounded retry handles a draft cleared without a status event. The caller keeps
/// its queued delivery for the next idle event if the pane stays unavailable.
fn prompt(machine: &str, target: &str, text: &str, allow_working_claude: bool) -> Delivery {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let (status, kind) = agent_info(machine, target);
        let (Some(status), Some(kind)) = (status, kind) else {
            return Delivery::Held;
        };
        if !ready_for_input(&status)
            && !(allow_working_claude && kind == "claude" && status == "working")
        {
            return Delivery::Held;
        }
        if !matches!(kind.as_str(), "claude" | "codex") {
            return Delivery::Held;
        }
        if empty_composer(machine, target, &kind) {
            return if hx(machine, &["agent", "prompt", target, text]).ok() {
                Delivery::Sent
            } else {
                Delivery::Failed
            };
        }
        if Instant::now() >= deadline {
            return Delivery::Held;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@%+=:,./-_".contains(&b))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

fn remote_prefix() -> String {
    if cfg().remote_env.is_empty() {
        "export GIT_TERMINAL_PROMPT=0; ".into()
    } else {
        format!("export GIT_TERMINAL_PROMPT=0 {}; ", cfg().remote_env)
    }
}

fn ssh_cmd(host: &str, remote_command: String) -> Command {
    let mut c = Command::new("ssh");
    c.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        host,
        &remote_command,
    ]);
    c
}

/// Run a bash script here or on `machine` (an ssh host).
fn sh(machine: &str, script: &str, args: &[&str]) -> Out {
    let c = if machine.is_empty() {
        let mut c = Command::new("bash");
        c.args(["-s", "--"])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0");
        c
    } else {
        let qa: Vec<String> = args.iter().map(|a| quote(a)).collect();
        ssh_cmd(
            machine,
            format!("{}bash -s -- {}", remote_prefix(), qa.join(" ")),
        )
    };
    run(c, Some(script))
}

/// Run the horch at `path` on another machine (a remote worker or hook talking to its lead). Echoes its output.
fn ssh_horch(host: &str, path: &str, args: &[String]) -> i32 {
    let inner: Vec<String> = std::iter::once(quote(path))
        .chain(args.iter().map(|a| quote(a)))
        .collect();
    let r = run(
        ssh_cmd(
            host,
            format!(
                "{}exec \"$SHELL\" -lc {}",
                remote_prefix(),
                quote(&inner.join(" "))
            ),
        ),
        None,
    );
    print!("{}", r.stdout);
    eprint!("{}", r.stderr);
    r.code
}

/// If this run lives on another machine, forward the command to it and exit.
fn forward_if_remote(run: &str, argv: &[String]) {
    if run.is_empty() || cfg().runs.join(run).is_dir() {
        return;
    }
    if let Ok(reg) = fs::read_to_string(cfg().remote.join("runs").join(run)) {
        let mut f = reg.split_whitespace();
        if let Some(host) = f.next() {
            exit(ssh_horch(host, f.next().unwrap_or("horch"), argv));
        }
    }
}

/// Tell a worker machine which machine leads this run and pane, and where horch lives there.
fn register_remote(machine: &str, run: &str, pane: &str) {
    let me = cfg().me.to_string_lossy();
    let r = sh(
        machine,
        r#"mkdir -p ~/.local/state/horch/remote/runs ~/.local/state/horch/remote/panes
echo "$1 $5" > ~/.local/state/horch/remote/runs/"$2"
echo "$1 $3 $5" > ~/.local/state/horch/remote/panes/"$4""#,
        &[&cfg().host, run, machine, &pane.replace(':', "_"), &me],
    );
    if !r.ok() {
        die(&format!(
            "could not register on {machine}: {}",
            r.stderr.trim()
        ));
    }
}

/// How an agent on this machine should invoke horch: "horch" when that resolves to this binary, else its path.
fn invoke_here() -> String {
    let on_path = std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p)
            .any(|d| fs::canonicalize(d.join("horch")).is_ok_and(|x| x == cfg().me))
    });
    if on_path {
        "horch".into()
    } else {
        cfg().me.to_string_lossy().into_owned()
    }
}

/// The horch binary on another herdr machine, found from where herdr installed the plugin there.
fn horch_on(machine: &str) -> String {
    let r = hx(machine, &["plugin", "list", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&r.stdout).unwrap_or_default();
    json_at(&v, &["result", "plugins"])
        .and_then(|ps| ps.as_array())
        .and_then(|ps| {
            ps.iter()
                .find(|p| p.get("plugin_id").and_then(|x| x.as_str()) == Some(PLUGIN_ID))
        })
        .and_then(|p| p.get("plugin_root")?.as_str())
        .map(|root| format!("{}/bin/horch", root.trim_end_matches('/')))
        .unwrap_or_else(|| "horch".into())
}

/// Run itself as a subprocess (for commands that may be forwarded to another machine).
fn self_cmd(args: &[&str]) -> Out {
    let mut c = Command::new(&cfg().me);
    c.args(args);
    run(c, None)
}

// ---------- worktrees ----------

const PREPARE: &str = r#"
r=${1/#\~/$HOME}
cd "$r" || { echo "no repository at $1" >&2; exit 3; }
git remote set-head origin --auto >/dev/null || { echo "could not read origin's default branch (check git auth on this machine)" >&2; exit 4; }
def=$(git symbolic-ref --short refs/remotes/origin/HEAD) || exit 4
base=${2:-$def}
case $base in origin/*) git fetch -q origin "${base#origin/}" || { echo "git fetch origin ${base#origin/} failed" >&2; exit 5; } ;; esac
echo "$base"
"#;

const LOSS: &str = r#"
p=$1; br=$2
if [ -n "$(git -C "$p" status --porcelain 2>/dev/null)" ]; then echo dirty
elif [ -z "$(git -C "$p" branch -r --contains HEAD 2>/dev/null)" ] && \
     [ -z "$(git -C "$p" branch --contains HEAD --format='%(refname:short)' 2>/dev/null | grep -vx "$br")" ]; then echo unpushed
else echo ok; fi
"#;

/// Stops processes still running in a removed worktree (an agent's background commands outlive its pane).
/// TERM, then KILL after a second. Never touches this script's own ancestors. Prints how many it stopped.
const SWEEP: &str = r#"
p=${1/#\~/$HOME}; p=${p%/}
[ -n "$p" ] && [ "$p" != "$HOME" ] && [ "$p" != / ] || { echo 0; exit 0; }
keep=" "; a=$$; while [ "$a" -gt 1 ] 2>/dev/null; do keep="$keep$a "; a=$(ps -o ppid= -p "$a" | tr -d ' '); done
pids() {
  if [ -d /proc/self ]; then
    for d in /proc/[0-9]*; do
      c=$(readlink "$d/cwd" 2>/dev/null) || continue
      case "$c" in "$p" | "$p/"* | "$p (deleted)") echo "${d#/proc/}" ;; esac
    done
  else
    lsof -a -u "$(id -u)" -d cwd -Fpn 2>/dev/null | awk -v p="$p" '
      /^p/ { pid = substr($0, 2) }
      /^n/ { n = substr($0, 2); if (n == p || index(n, p "/") == 1) print pid }'
  fi | while read -r x; do case "$keep" in *" $x "*) ;; *) echo "$x" ;; esac; done
}
list=$(pids)
[ -z "$list" ] && { echo 0; exit 0; }
kill -TERM $list 2>/dev/null; sleep 1
left=$(pids); [ -n "$left" ] && kill -KILL $left 2>/dev/null
echo "$list" | wc -w | tr -d ' '
"#;

/// Stop leftovers in a removed worktree and say so, or say nothing.
fn sweep(machine: &str, path: &str) -> String {
    match sh(machine, SWEEP, &[path]).stdout.trim() {
        "" | "0" => String::new(),
        n => format!("; stopped {n} leftover process(es)"),
    }
}

/// Run $HORCH_WORKTREE_CMD with arguments, letting the shell split the command itself.
fn worktree_cmd(machine: &str, args: &[&str]) -> Out {
    let mut c = Command::new("sh");
    c.arg("-c")
        .arg(format!("{} \"$@\"", cfg().worktree_cmd))
        .arg("horch");
    if !machine.is_empty() {
        c.args(["--machine", machine]);
    }
    c.args(args);
    run(c, None)
}

/// Where a new worker landed.
struct Placed {
    pane: String,
    workspace: Option<String>,
    path: Option<String>,
    repo: String,
    base: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum TrustChoice {
    SelectYes,
    Confirm,
}

fn repository_trust_dialog<'a>(
    kind: &str,
    path: &str,
    screen: &'a str,
) -> Option<(&'a str, TrustChoice)> {
    let (heading, root_label) = match kind {
        "claude" => (
            "Accessing workspace:",
            "This folder is part of the repository at:",
        ),
        "codex" => (
            "Folder access",
            "Note: You’re in a subdirectory of a Git project. Trusting will apply to the repository root:",
        ),
        _ => return None,
    };
    let lines: Vec<_> = screen
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let start = lines.iter().position(|line| *line == heading)?;
    let [shown_path, body @ ..] = &lines[start + 1..] else {
        return None;
    };
    if *shown_path != path || !Path::new(path).is_absolute() {
        return None;
    }
    let root_index = body.iter().position(|line| *line == root_label)?;
    let [root, tail @ ..] = &body[root_index + 1..] else {
        return None;
    };
    if !Path::new(root).is_absolute() {
        return None;
    }

    // Only prose can soft-wrap. Paths, menu options and their selection markers
    // are compared as complete lines.
    let choice = match kind {
        "claude" => {
            if body[..root_index].join(" ")
                != concat!(
                    "Quick safety check: Is this a project you created or one you trust? ",
                    "(Like your own code, a well-known open source project, or work from your team). ",
                    "If not, take a moment to review what's in this folder first. ",
                    "Claude Code'll be able to read, edit, and execute files here. Security guide"
                )
            {
                return None;
            }
            let [
                notice @ ..,
                first,
                second,
                "Enter to confirm · Esc to cancel",
            ] = tail
            else {
                return None;
            };
            if notice.join(" ")
                != "Saying yes trusts that whole repository, including anything added there later, and its settings can run commands."
            {
                return None;
            }
            match (*first, *second) {
                ("❯ No, exit", "Yes, I trust this folder and its repository") => {
                    TrustChoice::SelectYes
                }
                ("No, exit", "❯ Yes, I trust this folder and its repository") => {
                    TrustChoice::Confirm
                }
                _ => return None,
            }
        }
        "codex" => {
            let [
                notice @ ..,
                "› 1. Trust and continue",
                "2. Back to Agent Command Center",
                "enter continue · esc back",
            ] = tail
            else {
                return None;
            };
            if root_index != 0
                || notice.join(" ")
                    != concat!(
                        "Trust this folder? Codex can read, edit, and run files here, subject to your permission settings. ",
                        "Folder settings can run code automatically, even without a model request. ",
                        "Continue only if you trust these files. Your trust decision will be saved."
                    )
            {
                return None;
            }
            TrustChoice::Confirm
        }
        _ => return None,
    };
    Some((root, choice))
}

/// Check the live agent in the pane returned by worktree creation.
fn blocked_start_agent(
    machine: &str,
    pane: &str,
    agent: &str,
    kind: &str,
    path: &str,
) -> Option<serde_json::Value> {
    let result = hx(machine, &["agent", "get", pane]);
    let mut response: serde_json::Value = serde_json::from_str(&result.stdout).ok()?;
    let live = response.get_mut("result")?.get_mut("agent")?.take();
    (result.ok()
        && live["pane_id"] == pane
        && live["name"] == agent
        && live["agent"] == kind
        && live["foreground_cwd"] == path
        && live["agent_status"] == "blocked"
        && live["launch_pending"] == true)
        .then_some(live)
}

fn accept_startup_trust(
    machine: &str,
    pane: &str,
    agent: &str,
    kind: &str,
    path: &str,
    repo: &str,
) -> Option<()> {
    let live = blocked_start_agent(machine, pane, agent, kind, path)?;
    let read = || hx(machine, &["agent", "read", pane, "--source", "visible"]);
    let screen = read();
    if !screen.ok() {
        return None;
    }
    let (root, mut choice) = repository_trust_dialog(kind, path, &screen.stdout)?;
    // Resolve both paths on the worker machine. A linked worktree prompt can
    // grant trust outside the new checkout, so verify its repository too.
    if !sh(
        machine,
        r#"
        shown=$(cd -P -- "$1" && pwd -P) || exit 1
        expected=$(cd -P -- "${2/#\~/$HOME}" && pwd -P) || exit 1
        [[ "$shown" == "$expected" ]]
    "#,
        &[root, repo],
    )
    .ok()
    {
        return None;
    }

    let send = |key| hx(machine, &["agent", "send-keys", pane, key]).ok();
    let mut current = read();
    if !current.ok()
        || current.stdout != screen.stdout
        || blocked_start_agent(machine, pane, agent, kind, path)? != live
    {
        return None;
    }
    if choice == TrustChoice::SelectYes {
        if !send("down") {
            return None;
        }
        // Read the redraw before confirming. A stale refusal or any changed
        // dialog results in escalation, with no Enter sent.
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            current = read();
            if !current.ok() {
                return None;
            }
            let (current_root, current_choice) =
                repository_trust_dialog(kind, path, &current.stdout)?;
            if current_root != root {
                return None;
            }
            choice = current_choice;
            if choice == TrustChoice::Confirm {
                break;
            }
        }
    }
    (choice == TrustChoice::Confirm
        && blocked_start_agent(machine, pane, agent, kind, path)? == live
        && send("enter"))
    .then_some(())
}

/// Create a worktree on origin's default branch (or `base`) and start the agent in it.
fn wt_new(
    machine: &str,
    repo: &str,
    branch: &str,
    kind: &str,
    agent: &str,
    base: Option<&str>,
    trust_repo: bool,
) -> Result<Placed, String> {
    if !cfg().worktree_cmd.is_empty() {
        let mut args = vec!["new", repo, branch, "--agent", kind, "--name", agent];
        if let Some(b) = base {
            args.extend(["--base", b]);
        }
        let r = worktree_cmd(machine, &args);
        let field = |k: &str| {
            r.stdout.lines().find_map(|l| {
                let (key, v) = l.split_once(':')?;
                (key == k).then(|| v.trim().to_string())
            })
        };
        return match (r.ok(), field("pane")) {
            (true, Some(pane)) => Ok(Placed {
                pane,
                workspace: field("workspace"),
                path: field("path"),
                repo: repo.into(),
                base: None,
            }),
            _ => Err(format!("{} failed:\n{}", cfg().worktree_cmd, r.both())),
        };
    }
    let repo = if machine.is_empty() {
        let p = expand(repo);
        std::path::absolute(&p)
            .unwrap_or(p)
            .to_string_lossy()
            .into_owned()
    } else if repo.starts_with('/') || repo.starts_with('~') {
        repo.to_string()
    } else {
        return Err("--repo on another machine must be an absolute path or start with ~".into());
    };
    let r = sh(machine, PREPARE, &[&repo, base.unwrap_or("")]);
    if !r.ok() {
        let at = if machine.is_empty() {
            &cfg().host
        } else {
            machine
        };
        return Err(format!(
            "preparing {repo} on {at} failed: {}",
            r.stderr.trim()
        ));
    }
    let base = r
        .stdout
        .trim()
        .lines()
        .last()
        .unwrap_or_default()
        .to_string();
    let label = format!(
        "{}:{branch}",
        repo.trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(&repo)
    );
    let r = hx(
        machine,
        &[
            "worktree",
            "create",
            "--cwd",
            &repo,
            "--branch",
            branch,
            "--base",
            &base,
            "--label",
            &label,
            "--no-focus",
        ],
    );
    let v: Option<serde_json::Value> = serde_json::from_str(&r.stdout).ok();
    let get = |p: &[&str]| {
        v.as_ref()
            .and_then(|v| json_at(v, p))
            .and_then(|x| x.as_str())
            .map(String::from)
    };
    let (Some(pane), Some(ws), Some(path)) = (
        get(&["result", "root_pane", "pane_id"]),
        get(&["result", "workspace", "workspace_id"]),
        get(&["result", "worktree", "path"]),
    ) else {
        return Err(format!("herdr worktree create failed: {}", r.both()));
    };
    // A branch made from origin/<x> tracks origin/<x>; let its first push set its own upstream.
    sh(
        machine,
        r#"git -C "$1" branch --unset-upstream 2>/dev/null; true"#,
        &[&path],
    );
    let s = hx(
        machine,
        &["agent", "start", agent, "--kind", kind, "--pane", &pane],
    );
    if !s.ok() && !s.both().contains("agent_not_ready") {
        return Err(format!("agent start failed: {}", s.both()));
    }
    if trust_repo
        && !s.ok()
        && matches!(kind, "claude" | "codex")
        && accept_startup_trust(machine, &pane, agent, kind, &path, &repo).is_some()
    {
        println!("confirmed repository trust in {kind} startup for {path}");
        hx(
            machine,
            &[
                "agent",
                "wait",
                &pane,
                "--until",
                "idle",
                "--until",
                "done",
                "--timeout",
                "5000",
            ],
        );
    }
    Ok(Placed {
        pane,
        workspace: Some(ws),
        path: Some(path),
        repo,
        base: Some(base),
    })
}

/// Remove an attempt's worktree and branch unless that would lose work.
fn wt_rm(at: &Attempt, force: bool) -> Result<String, String> {
    let m = at.machine.as_str();
    if !cfg().worktree_cmd.is_empty() {
        let mut args = vec!["rm", at.agent.as_str()];
        if force {
            args.push("--force");
        }
        let r = worktree_cmd(m, &args);
        let msg = r.both().trim().to_string();
        return if r.ok() {
            Ok(msg + &sweep(m, at.path.as_deref().unwrap_or_default()))
        } else {
            Err(msg)
        };
    }
    let path = at.path.as_deref().unwrap_or_default();
    let loss = sh(m, LOSS, &[path, &at.branch]).stdout.trim().to_string();
    if loss != "ok" && !force {
        let why = match loss.as_str() {
            "dirty" => "uncommitted changes",
            "unpushed" => "commits on no remote or other branch",
            "" => "unknown state",
            x => x,
        };
        return Err(format!("{why} in {path} (use --force to discard)"));
    }
    let ws = at.workspace.as_deref().unwrap_or_default();
    let r = hx(m, &["worktree", "remove", "--workspace", ws, "--force"]);
    if !r.ok() {
        return Err(format!("herdr worktree remove failed: {}", r.both().trim()));
    }
    sh(
        m,
        r#"git -C "${1/#\~/$HOME}" branch -D "$2" >/dev/null 2>&1; true"#,
        &[&at.repo, &at.branch],
    );
    Ok(format!("removed {path} ({}){}", at.branch, sweep(m, path)))
}

// ---------- mail ----------

/// Drop one message in the lead's mailbox, then wake the lead.
fn post(d: &RunDir, typ: &str, task: &str, body: &str, from: &str) {
    let m = Mail {
        typ: typ.into(),
        task: task.into(),
        from: from.into(),
        at: now(),
        body: body.into(),
    };
    wj(
        &d.0.join("mail/new")
            .join(format!("{}-{task}-{typ}.json", nanos())),
        &m,
    );
    wake_lead(d);
}

fn wake_lead(d: &RunDir) {
    let meta = d.meta();
    let new = d.new_mail();
    let Some(last) = new.last() else { return };
    // Do not repeat a pointer for mail the lead was already told about.
    let mark = d.0.join(".pointed");
    if fs::read_to_string(&mark).is_ok_and(|s| s.as_str() >= last.as_str()) {
        return;
    }
    let text = format!(
        "[horch] {} new message(s). Run `{} check --run {}` (ignore if already read).",
        new.len(),
        invoke_here(),
        meta.id
    );
    if prompt(&meta.lead_machine, &meta.lead_pane, &text, true) == Delivery::Sent {
        let _ = fs::write(&mark, last);
    }
}

/// Send everything queued for a worker in one prompt. Call only when the worker is idle.
fn deliver_outbox(d: &RunDir, t: &Task, header: bool) -> Option<Delivery> {
    let od = d.outbox(&t.id);
    let files = ls(&od);
    let first = files.first()?;
    let a = t.attempts.last()?;
    let mut body = files
        .iter()
        .map(|f| read_text(&od.join(f)))
        .collect::<Vec<_>>()
        .join("\n\n");
    if header && !first.starts_with("0-preamble") {
        body = format!("[horch] Message from your lead:\n\n{body}");
    }
    let delivery = prompt(&a.machine, &a.agent, &body, false);
    if delivery == Delivery::Sent {
        for f in &files {
            let _ = fs::remove_file(od.join(f));
        }
    }
    Some(delivery)
}

// ---------- worker preamble ----------

/// `h` is how the worker invokes horch on its own machine.
fn preamble(h: &str, run: &str, task: &str, spec: &str) -> String {
    let max_active = cfg().max_active;
    format!(
        r#"You are a worker agent under a lead, coordinated through horch on herdr. Your lead cannot see this screen.
Talk to your lead only with these commands. run={run} task={task}

  # A question that needs the lead's judgment. Send it, then end your turn; the answer arrives here.
  {h} ask --run {run} --task {task} "<question>"

  # You cannot make progress.
  {h} escalate --run {run} --task {task} "<what is blocking you>"

  # Finished. Send exactly once. Three sentences: what you did, what you found, what is left.
  # Include evidence (commits, PR, test results).
  {h} done --run {run} --task {task} --outcome succeeded "<summary>"
  {h} done --run {run} --task {task} --outcome failed "<why it could not be done>"

A failing command or check is a result to report, not by itself a failed task.
Push, merge or deploy only when the spec says so.

If the work is big enough to split, you may become a sub-lead (do small work yourself):
  {h} init --parent {run} --task {task} "<sub-goal>"
  Then add and start sub-workers with {h} add / {h} start (at most {max_active} active; see {h} help).
  Sub-workers on this machine and repository can be merged into your branch directly.
  To start them on top of your branch, pass --base <your branch>.
  After starting them, end your turn. A [horch] line arrives here when they write.
  Answer their questions yourself when you can, otherwise ask up with {h} ask. When all of them are done,
  check and integrate their work, run {h} clean to remove their worktrees, then report up with done.

=== TASK {task} ===
{spec}
"#
    )
}

// ---------- argument parsing ----------

/// Remaining arguments; options are taken out as they are read.
struct Args(Vec<String>);

impl Args {
    fn opt(&mut self, name: &str) -> Option<String> {
        let i = self.0.iter().position(|a| a == name)?;
        if i + 1 >= self.0.len() {
            die(&format!("{name} needs a value"));
        }
        let v = self.0.remove(i + 1);
        self.0.remove(i);
        Some(v)
    }
    fn flag(&mut self, name: &str) -> bool {
        match self.0.iter().position(|a| a == name) {
            Some(i) => {
                self.0.remove(i);
                true
            }
            None => false,
        }
    }
    fn text(&self) -> String {
        self.0.join(" ")
    }
}

// ---------- lead commands ----------

fn cmd_init(mut a: Args) {
    let nudge_worker = a.flag("--nudge-worker");
    let prun = a.opt("--parent");
    let ptask = a.opt("--task");
    let objective = a.text();
    if objective.is_empty() {
        die("usage: horch init [--nudge-worker] [--parent RUN --task TASK] <objective>");
    }
    let pane = std::env::var("HERDR_PANE_ID")
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| die("run this inside a herdr pane"));
    let tag = random_tag();
    let run = format!("{}{tag}", strftime("r%m%d-%H%M%S-"));
    let mut depth = 0;
    let mut parent = None;
    if let Some(prun) = prun {
        let ptask = ptask.unwrap_or_else(|| die("--parent needs --task"));
        // Mark the parent task as managing and learn its depth (forwarded if the parent run is elsewhere).
        let child = format!("{}:{run}", cfg().host);
        let r = self_cmd(&["_managing", "--run", &prun, "--task", &ptask, &child]);
        if !r.ok() {
            die(&format!(
                "could not mark the parent task: {}",
                r.stderr.trim()
            ));
        }
        let pdepth: u32 = r
            .stdout
            .trim()
            .lines()
            .last()
            .and_then(|l| l.trim().parse().ok())
            .unwrap_or_else(|| die("bad depth from parent"));
        depth = pdepth + 1;
        if depth > cfg().max_depth {
            self_cmd(&["_managing", "--run", &prun, "--task", &ptask, "--undo", "-"]);
            die(&format!(
                "depth {depth} exceeds HORCH_MAX_DEPTH={}. Do it yourself or ask your lead to split it",
                cfg().max_depth
            ));
        }
        parent = Some(Parent {
            run: prun,
            task: ptask,
        });
    }
    let d = cfg().runs.join(&run);
    for sub in ["tasks", "mail/new", "mail/cur", "outbox"] {
        fs::create_dir_all(d.join(sub)).unwrap_or_else(|e| die(&format!("mkdir: {e}")));
    }
    let meta = Run {
        id: run.clone(),
        objective,
        lead_pane: pane,
        lead_machine: String::new(),
        tag,
        depth,
        parent,
        closed: false,
        stall_notified: false,
        nudge_worker,
        created: now(),
    };
    RunDir(d).save_meta(&meta);
    let _ = fs::write(cfg().state.join("current"), &run);
    println!("{run}");
}

fn cmd_add(mut a: Args) {
    let run = current_run(a.opt("--run"));
    let deps: Vec<String> = a
        .opt("--deps")
        .unwrap_or_default()
        .split(',')
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect();
    let spec_file = a.opt("--spec-file");
    if a.0.is_empty() {
        die("usage: horch add <task-id> (--spec-file F | <spec>) [--deps a,b]");
    }
    let tid = a.0.remove(0);
    if !valid_task_id(&tid) {
        die("task id must match [a-z][a-z0-9_-]{0,27}");
    }
    let spec = match spec_file {
        Some(f) => read_text(Path::new(&f)),
        None => a.text(),
    };
    if spec.trim().is_empty() {
        die("empty spec");
    }
    let d = RunDir::open(&run);
    {
        let _l = d.lock();
        if d.task_path(&tid).exists() {
            die(&format!("task '{tid}' already exists"));
        }
        fs::write(d.spec_path(&tid), &spec).unwrap_or_else(|e| die(&format!("write spec: {e}")));
        d.save(&Task {
            id: tid.clone(),
            status: Status::Pending,
            deps,
            failures: 0,
            attempts: vec![],
            seen_working: false,
            nudged: false,
            blocked_notified: false,
            child: None,
            created: now(),
        });
        d.promote();
    }
    println!("{}", d.task(&tid).status.as_str());
}

fn cmd_start(mut a: Args) {
    let run = current_run(a.opt("--run"));
    let repo = a.opt("--repo").unwrap_or_else(|| die("--repo is required"));
    let kind = a.opt("--agent").unwrap_or_else(|| "codex".into());
    let machine = a.opt("--machine").unwrap_or_default();
    let force = a.flag("--force");
    let branch = a.opt("--branch");
    let base = a.opt("--base");
    let trust_repo =
        a.flag("--trust-repo") || std::env::var("HORCH_TRUST_REPO").as_deref() == Ok("1");
    let Some(tid) = a.0.first().cloned() else {
        die(
            "usage: horch start <task> --repo R [--agent codex|claude] [--machine M] [--branch B] [--base REF] [--trust-repo] [--force]",
        )
    };
    let d = RunDir::open(&run);
    let agent = format!("{tid}-{}", d.meta().tag); // unique per machine
    let branch = branch.unwrap_or_else(|| format!("horch/{agent}"));
    {
        let _l = d.lock();
        let mut t = d.task(&tid);
        if !matches!(t.status, Status::Ready | Status::Failed | Status::Cancelled) {
            die(&format!(
                "task '{tid}' is {}; only ready tasks start",
                t.status.as_str()
            ));
        }
        if t.failures >= BREAKER && !force {
            die(&format!(
                "task '{tid}' failed {} times. Look at it, then use --force",
                t.failures
            ));
        }
        let active: Vec<String> = d
            .tasks()
            .into_iter()
            .filter(|x| x.status.active())
            .map(|x| x.id)
            .collect();
        if active.len() >= cfg().max_active && !force {
            die(&format!(
                "{} active ({}), limit {} (HORCH_MAX_ACTIVE). Wait for one to finish or hand a group to a sub-lead",
                active.len(),
                active.join(","),
                cfg().max_active
            ));
        }
        if t.status == Status::Cancelled {
            let _ = fs::remove_dir_all(d.outbox(&tid));
        }
        t.status = Status::Running; // claim before the slow part so two starts cannot race
        d.save(&t);
    }
    let placed = match wt_new(
        &machine,
        &repo,
        &branch,
        &kind,
        &agent,
        base.as_deref(),
        trust_repo,
    ) {
        Ok(p) => p,
        Err(e) => {
            let _l = d.lock();
            let mut t = d.task(&tid);
            t.status = Status::Ready;
            d.save(&t);
            die(&e);
        }
    };
    let spec = read_text(&d.spec_path(&tid));
    if !machine.is_empty() {
        register_remote(&machine, &run, &placed.pane);
    }
    let (st, sent) = {
        let _l = d.lock();
        let mut t = d.task(&tid);
        t.attempts.push(Attempt {
            n: t.attempts.len() as u32 + 1,
            agent: agent.clone(),
            kind: kind.clone(),
            machine: machine.clone(),
            pane: placed.pane.clone(),
            workspace: placed.workspace.clone(),
            path: placed.path.clone(),
            repo: placed.repo.clone(),
            base: placed.base.clone(),
            branch: branch.clone(),
            started: now(),
            ..Default::default()
        });
        t.seen_working = false;
        t.nudged = false;
        d.save(&t);
        // The preamble goes through the outbox too. If the worker is stuck on a startup dialog,
        // the lead is told, and the hook delivers the preamble once the worker is idle.
        let od = d.outbox(&tid);
        fs::create_dir_all(&od).unwrap_or_else(|e| die(&format!("mkdir: {e}")));
        fs::write(
            od.join("0-preamble.md"),
            preamble(
                &if machine.is_empty() {
                    invoke_here()
                } else {
                    horch_on(&machine)
                },
                &run,
                &tid,
                &spec,
            ),
        )
        .unwrap_or_else(|e| die(&format!("write: {e}")));
        let st = agent_status(&machine, &agent);
        let sent = ready_for_input(&st) && deliver_outbox(&d, &t, false) == Some(Delivery::Sent);
        let mut t = d.task(&tid);
        if st == "blocked" && !t.blocked_notified {
            // The hook may have missed it before the attempt existed.
            t.blocked_notified = true;
            d.save(&t);
            post(
                &d,
                "escalation",
                &tid,
                &format!(
                    "Worker is stuck on a startup dialog. Look with `{} read {tid}`.",
                    invoke_here()
                ),
                "start",
            );
        }
        (st, sent)
    };
    let queued = if sent {
        String::new()
    } else {
        format!("  [worker is {st}; preamble queued]")
    };
    println!(
        "started {tid} (agent {agent}): {kind} {} {}{queued}",
        placed.pane,
        placed.path.unwrap_or_default()
    );
}

fn cmd_ls(mut a: Args) {
    let d = RunDir::open(&current_run(a.opt("--run")));
    let meta = d.meta();
    println!("run {}: {}", meta.id, meta.objective);
    for t in d.tasks() {
        let at = t.attempts.last();
        let deps = if t.deps.is_empty() {
            "-".to_string()
        } else {
            t.deps.join(",")
        };
        let where_ = at
            .map(|a| {
                if a.machine.is_empty() {
                    cfg().host.clone()
                } else {
                    a.machine.clone()
                }
            })
            .unwrap_or_default();
        let branch = at.map(|a| a.branch.as_str()).unwrap_or("");
        println!(
            "  {:<14} {:<10} deps={:<12} fail={} {} {}",
            t.id,
            t.status.as_str(),
            deps,
            t.failures,
            where_,
            branch
        );
    }
    let n = d.new_mail().len();
    if n > 0 {
        println!("  ({n} unread message(s))");
    }
}

/// Show a run and every sub-run below it, across machines.
fn cmd_tree(mut a: Args) {
    let run = current_run(a.opt("--run"));
    let ind: usize = a.opt("--indent").and_then(|s| s.parse().ok()).unwrap_or(0);
    let d = RunDir::open(&run);
    let m = d.meta();
    let pad = "  ".repeat(ind);
    let n = d.new_mail().len();
    let closed = if m.closed { " (closed)" } else { "" };
    let unread = if n > 0 {
        format!("  {n} unread")
    } else {
        String::new()
    };
    println!(
        "{pad}[{run}@{}] {}{closed}{unread}",
        cfg().host,
        m.objective
    );
    for t in d.tasks() {
        let at = t.attempts.last();
        let where_ = at
            .map(|a| {
                if a.machine.is_empty() {
                    cfg().host.clone()
                } else {
                    a.machine.clone()
                }
            })
            .unwrap_or_else(|| "-".into());
        println!(
            "{pad}  {:<12} {:<10} {} {}",
            t.id,
            t.status.as_str(),
            where_,
            at.map(|a| a.agent.as_str()).unwrap_or("")
        );
        if let Some((host, crun)) = t.child.as_deref().and_then(|c| c.split_once(':')) {
            let sub = vec![
                "--run".to_string(),
                crun.to_string(),
                "--indent".to_string(),
                (ind + 2).to_string(),
            ];
            if host == cfg().host {
                cmd_tree(Args(sub));
            } else {
                ssh_horch(
                    host,
                    &horch_on(host),
                    &[vec!["tree".to_string()], sub].concat(),
                );
            }
        }
    }
}

fn cmd_check(mut a: Args) {
    let d = RunDir::open(&current_run(a.opt("--run")));
    let files = {
        let _l = d.lock();
        let files = d.new_mail();
        for f in &files {
            let src = d.0.join("mail/new").join(f);
            match rj::<Mail>(&src) {
                Some(m) => {
                    println!("--- {}  task={}  from={}  {}", m.typ, m.task, m.from, m.at);
                    println!("{}", m.body);
                }
                None => println!(
                    "--- unreadable message, kept as {}",
                    d.0.join("mail/cur").join(f).display()
                ),
            }
            let _ = fs::rename(&src, d.0.join("mail/cur").join(f));
        }
        files
    };
    if files.is_empty() {
        println!("(no new messages)");
    } else {
        let h = invoke_here();
        println!("---\nanswer: {h} reply <task> \"...\"   next: {h} ls");
    }
}

fn cmd_reply(mut a: Args) {
    let run = current_run(a.opt("--run"));
    if a.0.len() < 2 {
        die("usage: horch reply <task> <message>");
    }
    let tid = a.0.remove(0);
    let body = a.text();
    let d = RunDir::open(&run);
    let _l = d.lock();
    let mut t = d.task(&tid);
    let Some(at) = t.attempts.last().cloned() else {
        die(&format!("task '{tid}' was never started"))
    };
    if t.status == Status::Cancelled {
        die(&format!("task '{tid}' was cancelled"));
    }
    if t.status == Status::Waiting {
        t.status = if t.child.is_some() {
            Status::Managing
        } else {
            Status::Running
        };
        d.save(&t);
    }
    let od = d.outbox(&tid);
    fs::create_dir_all(&od).unwrap_or_else(|e| die(&format!("mkdir: {e}")));
    fs::write(od.join(format!("{}.md", nanos())), &body)
        .unwrap_or_else(|e| die(&format!("write: {e}")));
    // Codex treats input during a turn as steering and drops the end of the original instruction.
    // Deliver only when the worker is idle; otherwise the hook delivers when it becomes idle.
    let st = agent_status(&at.machine, &at.agent);
    if ready_for_input(&st) {
        println!(
            "{}",
            match deliver_outbox(&d, &t, true) {
                Some(Delivery::Sent) => "delivered",
                Some(Delivery::Held) => "worker input unavailable; kept in outbox",
                _ => "delivery failed; kept in outbox",
            }
        );
    } else {
        println!("worker is {st}; queued until it is idle");
    }
}

fn cmd_read(mut a: Args) {
    let d = RunDir::open(&current_run(a.opt("--run")));
    let Some(tid) = a.0.first() else {
        die("usage: horch read <task> [lines]")
    };
    let t = d.task(tid);
    let Some(at) = t.attempts.last() else {
        die(&format!("task '{tid}' was never started"))
    };
    let lines = a.0.get(1).map(String::as_str).unwrap_or("60");
    let r = hx(
        &at.machine,
        &[
            "agent",
            "read",
            &at.agent,
            "--source",
            "recent-unwrapped",
            "--lines",
            lines,
        ],
    );
    print!(
        "{}",
        if r.stdout.is_empty() {
            r.stderr
        } else {
            r.stdout
        }
    );
}

/// Cancel tasks: stop their agents, drop queued messages, and cancel any sub-run they lead.
/// Worktrees stay for inspection; `clean` removes them.
fn cmd_cancel(mut a: Args) {
    let argv: Vec<String> = std::iter::once("cancel".to_string())
        .chain(a.0.iter().cloned())
        .collect();
    let run = current_run(a.opt("--run"));
    let all = a.flag("--all");
    forward_if_remote(&run, &argv);
    let d = RunDir::open(&run);
    let ids: Vec<String> = if all {
        d.tasks()
            .into_iter()
            .filter(|t| !t.status.settled())
            .map(|t| t.id)
            .collect()
    } else if a.0.is_empty() {
        die("usage: horch cancel <task>... | --all")
    } else {
        a.0.clone()
    };
    for tid in ids {
        let (was, at, child) = {
            let _l = d.lock();
            let mut t = d.task(&tid);
            if t.status.settled() {
                println!("{tid}: already {}", t.status.as_str());
                continue;
            }
            let was = t.status;
            t.status = Status::Cancelled;
            if let Some(last) = t.attempts.last_mut() {
                last.ended = Some(now());
                last.outcome = Some("cancelled".into());
            }
            d.save(&t);
            let od = d.outbox(&tid);
            let _ = fs::remove_dir_all(&od);
            if was.active() && t.attempts.last().is_some() {
                fs::create_dir_all(&od)
                    .and_then(|_| fs::write(od.join("cancel.md"), CANCEL_NOTICE))
                    .unwrap_or_else(|e| die(&format!("queue cancellation notice: {e}")));
            }
            (was, t.attempts.last().cloned(), t.child.clone())
        };
        if let Some((host, crun)) = child.as_deref().and_then(|c| c.split_once(':')) {
            let sub = [
                "cancel".to_string(),
                "--run".into(),
                crun.into(),
                "--all".into(),
            ];
            if host == cfg().host {
                let args: Vec<&str> = sub.iter().map(String::as_str).collect();
                print!("{}", self_cmd(&args).stdout);
            } else {
                ssh_horch(host, &horch_on(host), &sub);
            }
        }
        let stopped = match &at {
            Some(at) if was.active() => stop_agent(&d, &tid, at),
            _ => "no agent".into(),
        };
        println!("{tid}: cancelled (was {}; {stopped})", was.as_str());
    }
    if all {
        let mut m = d.meta();
        m.closed = true;
        d.save_meta(&m);
    }
}

/// Interrupt the agent's turn and, once it is idle, tell it the task is cancelled.
fn stop_agent(d: &RunDir, tid: &str, at: &Attempt) -> String {
    let (machine, agent) = (at.machine.as_str(), at.agent.as_str());
    let interrupted = {
        let _l = d.lock();
        if !pending_cancel(d, &d.task(tid), at) {
            return "cancellation notice no longer queued".into();
        }
        let (status, kind) = agent_info(machine, agent);
        status.as_deref() == Some("working")
            && kind.is_some_and(|kind| empty_composer(machine, agent, &kind))
            && hx(machine, &["agent", "send-keys", agent, "esc"]).ok()
    };
    if interrupted {
        hx(
            machine,
            &[
                "agent",
                "wait",
                agent,
                "--until",
                "idle",
                "--until",
                "done",
                "--timeout",
                "15000",
            ],
        );
    }
    let _l = d.lock();
    let t = d.task(tid);
    if !pending_cancel(d, &t, at) {
        return "cancellation notice no longer queued".into();
    }
    match deliver_outbox(d, &t, false) {
        Some(Delivery::Sent) => "agent stopped and told".into(),
        _ => "cancellation notice queued; check the pane with horch read".into(),
    }
}

fn pending_cancel(d: &RunDir, t: &Task, at: &Attempt) -> bool {
    t.status == Status::Cancelled
        && t.attempts
            .last()
            .is_some_and(|last| last.n == at.n && last.cleaned.is_none())
        && d.outbox(&t.id).join("cancel.md").is_file()
}

/// Remove worktrees of settled tasks. Refuses where work would be lost unless --force.
fn cmd_clean(mut a: Args) {
    let force = a.flag("--force");
    let d = RunDir::open(&current_run(a.opt("--run")));
    for t in d.tasks() {
        let Some(at) = t.attempts.last() else {
            continue;
        };
        if !t.status.settled() || at.cleaned.is_some() {
            continue;
        }
        match wt_rm(at, force) {
            Ok(msg) => {
                println!("{}: {msg}", t.id);
                let _l = d.lock();
                let mut t = d.task(&t.id);
                if let Some(last) = t.attempts.last_mut() {
                    last.cleaned = Some(now());
                }
                d.save(&t);
            }
            Err(msg) => println!("{}: {msg}", t.id),
        }
    }
}

// ---------- worker commands ----------

#[derive(Clone, Copy, PartialEq)]
enum WorkerMsg {
    Ask,
    Escalate,
    Done,
}

impl WorkerMsg {
    fn command(self) -> &'static str {
        match self {
            WorkerMsg::Ask => "ask",
            WorkerMsg::Escalate => "escalate",
            WorkerMsg::Done => "done",
        }
    }
    fn mail_type(self) -> &'static str {
        match self {
            WorkerMsg::Ask => "question",
            WorkerMsg::Escalate => "escalation",
            WorkerMsg::Done => "done",
        }
    }
}

fn worker_msg(mut a: Args, kind: WorkerMsg) {
    let mut argv: Vec<String> = std::iter::once(kind.command().to_string())
        .chain(a.0.iter().cloned())
        .collect();
    let run = current_run(a.opt("--run"));
    let tid = a
        .opt("--task")
        .or_else(|| std::env::var("HORCH_TASK").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| die("--task is required"));
    let outcome = a.opt("--outcome");
    let force = a.flag("--force");
    let body_file = a.opt("--body-file");
    let mut body = match body_file {
        Some(f) => read_text(Path::new(&f)),
        None => a.text(),
    };
    if body.trim().is_empty() {
        die("empty message");
    }
    let outcome = match (kind, outcome.as_deref()) {
        (WorkerMsg::Done, Some(o @ ("succeeded" | "failed"))) => o.to_string(),
        (WorkerMsg::Done, _) => die("--outcome succeeded|failed"),
        _ => String::new(),
    };
    if kind == WorkerMsg::Done {
        // A sub-lead reports only after its sub-run settles; reporting closes the sub-run.
        let kids = child_runs(&run, &tid);
        let busy: Vec<String> = kids
            .iter()
            .flat_map(|c| c.tasks())
            .filter(|x| x.status.open())
            .map(|x| x.id)
            .collect();
        if !busy.is_empty() && !force {
            die(&format!(
                "sub-tasks still open: {}. Finish or settle them first (or --force)",
                busy.join(",")
            ));
        }
        for c in kids {
            let mut m = c.meta();
            m.closed = true;
            c.save_meta(&m);
        }
        argv.retain(|x| x != "--force");
    }
    forward_if_remote(&run, &argv);
    let d = RunDir::open(&run);
    let _l = d.lock();
    let mut t = d.task(&tid);
    if t.status == Status::Cancelled {
        die(&format!(
            "task '{tid}' was cancelled by your lead. Stop working on it and do not send more horch commands for it."
        ));
    }
    t.seen_working = false;
    match kind {
        WorkerMsg::Ask => t.status = Status::Waiting,
        WorkerMsg::Escalate => {}
        WorkerMsg::Done => {
            t.status = if outcome == "succeeded" {
                Status::Completed
            } else {
                Status::Failed
            };
            if outcome == "failed" {
                t.failures += 1;
            }
            if let Some(last) = t.attempts.last_mut() {
                last.ended = Some(now());
                last.outcome = Some(outcome.clone());
            }
        }
    }
    d.save(&t);
    if kind == WorkerMsg::Done {
        let promoted = d.promote();
        if !promoted.is_empty() {
            body += &format!("\n\n(now ready: {})", promoted.join(", "));
        }
        body = format!("[{outcome}] {body}");
    }
    post(&d, kind.mail_type(), &tid, &body, "worker");
    let tail = if kind == WorkerMsg::Ask {
        " The answer will arrive in this pane. End your turn now."
    } else {
        ""
    };
    println!("sent.{tail}");
}

// ---------- hook ----------

fn tail_text(machine: &str, pane: &str) -> String {
    let out = hx(
        machine,
        &[
            "agent",
            "read",
            pane,
            "--source",
            "recent-unwrapped",
            "--lines",
            "200",
        ],
    )
    .stdout;
    let lines: Vec<&str> = out
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let text = lines[lines.len().saturating_sub(20)..].join("\n");
    let chars: Vec<char> = text.chars().collect();
    let text: String = chars[chars.len().saturating_sub(2500)..].iter().collect();
    if text.is_empty() {
        "(no output to show)".into()
    } else {
        text
    }
}

/// A sub-lead whose sub-run settled and whose mail is read, idling without reporting up: tell its lead once.
fn stalled_lead(d: &RunDir, meta: &mut Run) {
    let Some(p) = meta.parent.clone() else { return };
    if meta.stall_notified {
        return;
    }
    let tasks = d.tasks();
    if tasks.is_empty() || tasks.iter().any(|t| t.status.open()) || !d.new_mail().is_empty() {
        return;
    }
    meta.stall_notified = true;
    d.save_meta(meta);
    let summary: Vec<String> = tasks
        .iter()
        .map(|t| format!("{}={}", t.id, t.status.as_str()))
        .collect();
    let msg = format!(
        "[hook] every task in sub-run {} has settled ({}) but the sub-lead is idle without reporting",
        meta.id,
        summary.join(", ")
    );
    self_cmd(&["escalate", "--run", &p.run, "--task", &p.task, &msg]);
}

/// Remind a worker once per attempt. The caller has checked that its pane is idle.
fn nudge_worker(run: &str, task: &str, at: &Attempt) -> Delivery {
    let bin = quote(&if at.machine.is_empty() {
        invoke_here()
    } else {
        horch_on(&at.machine)
    });
    let args = format!("--run {run} --task {task}");
    let msg = format!(
        "[horch] Your turn ended without reporting. If finished, run `{bin} done {args} --outcome succeeded \"<summary>\"` (use failed if appropriate). If you need the lead's input, run `{bin} ask {args} \"<question>\"`."
    );
    prompt(&at.machine, &at.agent, &msg, false)
}

/// The agent in (machine, pane) changed to `st`. `machine` is the label as seen from here, "" for local.
fn handle_status(machine: &str, pane: &str, st: &str) {
    for run in ls(&cfg().runs) {
        let d = RunDir(cfg().runs.join(&run));
        let metadata = d.0.join("run.json");
        if !metadata.is_file() {
            continue;
        }
        let _l = d.lock();
        let Some(mut meta) = rj::<Run>(&metadata) else {
            continue;
        };
        if !meta.closed
            && machine == meta.lead_machine
            && meta.lead_pane == pane
            && ready_for_input(st)
        {
            wake_lead(&d);
            stalled_lead(&d, &mut meta);
        }
        for mut t in d.tasks() {
            let Some(at) = t.attempts.last() else {
                continue;
            };
            if at.machine != machine || at.pane != pane {
                continue;
            }
            if ready_for_input(st) && pending_cancel(&d, &t, at) {
                deliver_outbox(&d, &t, false);
                continue;
            }
            if meta.closed || !t.status.active() {
                continue;
            }
            match st {
                "working" => {
                    if t.status != Status::Managing && (!t.seen_working || t.blocked_notified) {
                        t.seen_working = true;
                        t.blocked_notified = false;
                        d.save(&t);
                    }
                }
                "idle" | "done" => {
                    if matches!(
                        deliver_outbox(&d, &t, true),
                        Some(Delivery::Sent | Delivery::Held)
                    ) {
                        continue;
                    }
                    if t.status == Status::Running && t.seen_working {
                        if meta.nudge_worker && !ready_for_input(&agent_status(machine, &at.agent))
                        {
                            continue;
                        }
                        t.seen_working = false;
                        if meta.nudge_worker && !t.nudged {
                            match nudge_worker(&meta.id, &t.id, at) {
                                Delivery::Held => continue,
                                Delivery::Sent => {
                                    t.nudged = true;
                                    d.save(&t);
                                    continue;
                                }
                                Delivery::Failed => {}
                            }
                        }
                        d.save(&t);
                        let msg = format!(
                            "Worker's turn ended without done or ask (status={st}). Last output:\n{}\n(full: {} read {})",
                            tail_text(machine, pane),
                            invoke_here(),
                            t.id
                        );
                        post(&d, "escalation", &t.id, &msg, "hook");
                    }
                }
                "blocked" if !t.blocked_notified => {
                    t.blocked_notified = true;
                    d.save(&t);
                    let msg = format!(
                        "Worker is stuck on an approval or question dialog. Look with `{} read {}`.",
                        invoke_here(),
                        t.id
                    );
                    post(&d, "escalation", &t.id, &msg, "hook");
                }
                _ => {}
            }
        }
    }
}

/// herdr pane.agent_status_changed hook. Forwards events of registered remote workers to their lead.
fn cmd_hook(_a: Args) {
    let ev: serde_json::Value = std::env::var("HERDR_PLUGIN_EVENT_JSON")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let s = |k: &str| {
        json_at(&ev, &["data", k])
            .and_then(|x| x.as_str())
            .map(String::from)
    };
    let (Some(pane), Some(st)) = (s("pane_id"), s("agent_status")) else {
        return;
    };
    if let Ok(reg) = fs::read_to_string(cfg().remote.join("panes").join(pane.replace(':', "_"))) {
        let f: Vec<&str> = reg.split_whitespace().collect();
        if let [lead, label, rest @ ..] = &f[..] {
            let path = rest.first().copied().unwrap_or("horch");
            ssh_horch(
                lead,
                path,
                &["_status".into(), (*label).into(), pane.clone(), st.clone()],
            );
        }
    }
    handle_status("", &pane, &st);
}

/// horch _status <machine-label> <pane> <status>: a status change forwarded from another machine.
fn cmd_status(a: Args) {
    let [m, pane, st] = &a.0[..] else {
        die("usage: horch _status <machine> <pane> <status>")
    };
    handle_status(m, pane, st);
}

/// horch _managing --run R --task T <host:run> [--undo]: mark a task as leading a sub-run. Prints its run's depth.
fn cmd_managing(mut a: Args) {
    let argv: Vec<String> = std::iter::once("_managing".to_string())
        .chain(a.0.iter().cloned())
        .collect();
    let run = a.opt("--run").unwrap_or_else(|| die("--run is required"));
    let tid = a.opt("--task").unwrap_or_else(|| die("--task is required"));
    let undo = a.flag("--undo");
    forward_if_remote(&run, &argv);
    let d = RunDir::open(&run);
    {
        let _l = d.lock();
        let mut t = d.task(&tid);
        if undo {
            t.status = Status::Running;
            t.child = None;
        } else {
            if !t.status.active() {
                die(&format!(
                    "task '{tid}' is {}; only a task in progress can become a sub-lead",
                    t.status.as_str()
                ));
            }
            let Some(child) = a.0.first() else {
                die("usage: horch _managing --run R --task T <host:run>")
            };
            t.status = Status::Managing;
            t.child = Some(child.clone());
        }
        d.save(&t);
    }
    println!("{}", d.meta().depth);
}

fn help() -> String {
    format!(
        "horch: lead/worker orchestration for coding agents on herdr

lead    init [--nudge-worker] [--parent RUN --task T] <objective>
        add <id> [--deps a,b] (--spec-file F | <spec>)
        start <id> --repo PATH [--agent codex|claude] [--machine M] [--branch B] [--base REF] [--trust-repo] [--force]
        ls | tree | check | reply <id> <message> | read <id> [lines] | cancel (<id>... | --all) | clean [--force]
worker  ask | escalate | done --outcome succeeded|failed     (all take --run R --task T <text>)

env     HORCH_MAX_ACTIVE={}  HORCH_MAX_DEPTH={}  HORCH_WORKTREE_CMD  HORCH_TRUST_REPO  HORCH_REMOTE_ENV  HORCH_HOST  HORCH_STATE
",
        cfg().max_active,
        cfg().max_depth
    )
}

fn main() {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    let _ = fs::create_dir_all(&cfg().state);
    let cmd = if argv.is_empty() {
        String::new()
    } else {
        argv.remove(0)
    };
    let a = Args(argv);
    match cmd.as_str() {
        "init" => cmd_init(a),
        "add" => cmd_add(a),
        "start" => cmd_start(a),
        "ls" => cmd_ls(a),
        "tree" => cmd_tree(a),
        "check" => cmd_check(a),
        "reply" => cmd_reply(a),
        "read" => cmd_read(a),
        "clean" => cmd_clean(a),
        "ask" => worker_msg(a, WorkerMsg::Ask),
        "escalate" => worker_msg(a, WorkerMsg::Escalate),
        "done" => worker_msg(a, WorkerMsg::Done),
        "cancel" => cmd_cancel(a),
        "_hook" => cmd_hook(a),
        "_status" => cmd_status(a),
        "_managing" => cmd_managing(a),
        "" | "help" | "-h" | "--help" => print!("{}", help()),
        _ => {
            print!("{}", help());
            exit(1)
        }
    }
}

#[cfg(test)]
mod trust_tests {
    use super::*;

    const CLAUDE: &str = include_str!("../test/fixtures/claude-repository-trust.txt");
    const CODEX: &str = include_str!("../test/fixtures/codex-repository-trust.txt");

    #[test]
    fn matches_captured_dialogs_and_selection() {
        assert_eq!(
            repository_trust_dialog("claude", "/worktrees/task", CLAUDE),
            Some(("/repo", TrustChoice::SelectYes))
        );
        let selected = CLAUDE.replace(
            "❯ No, exit\n   Yes, I trust this folder and its repository",
            "  No, exit\n ❯ Yes, I trust this folder and its repository",
        );
        assert_eq!(
            repository_trust_dialog("claude", "/worktrees/task", &selected),
            Some(("/repo", TrustChoice::Confirm))
        );
        assert_eq!(
            repository_trust_dialog("codex", "/worktrees/task", CODEX),
            Some(("/repo", TrustChoice::Confirm))
        );
    }

    #[test]
    fn rejects_other_kinds_paths_and_dialogs() {
        for (kind, screen) in [("claude", CLAUDE), ("codex", CODEX)] {
            assert!(repository_trust_dialog("other", "/worktrees/task", screen).is_none());
            assert!(repository_trust_dialog(kind, "/worktrees", screen).is_none());
            assert!(repository_trust_dialog(kind, "/worktrees/task/child", screen).is_none());
            let additional_dialog = format!("{screen}\n Run this command?\n 1. Yes");
            assert!(repository_trust_dialog(kind, "/worktrees/task", &additional_dialog).is_none());
            let wrong_worktree = screen.replace("/worktrees/task", "/worktrees/task-other");
            assert!(repository_trust_dialog(kind, "/worktrees/task", &wrong_worktree).is_none());
            let changed_dialog = screen.replace("can run", "might run");
            assert!(repository_trust_dialog(kind, "/worktrees/task", &changed_dialog).is_none());
        }
        let decline = CODEX.replace("› 1.", "  1.").replace("  2.", "› 2.");
        assert!(repository_trust_dialog("codex", "/worktrees/task", &decline).is_none());
    }
}
