//! Resident scorer workers. Each worker thread owns one scorer process,
//! which loads its data once and then answers one JSONL request per line.
//! A scorer that dies or answers garbage fails that trial and is restarted
//! for the next one.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const EXIT_GRACE: Duration = Duration::from_secs(5);

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

pub struct Job {
    pub trial_id: u64,
    pub request: Value,
}

pub struct Done {
    pub trial_id: u64,
    pub response: Result<Value>,
    pub wall_ms: u64,
    /// The scorer process could not be started at all.
    pub spawn_failed: bool,
    /// The scorer died before any scorer in the pool had answered: either the
    /// setup is broken or this trial crashes it, which only a later answer
    /// from another trial can tell apart.
    pub startup_failure: bool,
}

pub struct Pool {
    jobs: Option<Sender<Job>>,
    any_answered: Arc<AtomicBool>,
    pub results: Receiver<Done>,
    threads: Vec<JoinHandle<()>>,
}

struct Proc {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    answered: bool,
}

impl Proc {
    fn spawn(cmd: &[String]) -> Result<Proc> {
        let mut child = Command::new(&cmd[0])
            .args(&cmd[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("starting scorer {}", cmd[0]))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Proc {
            child,
            stdin: Some(stdin),
            stdout,
            answered: false,
        })
    }

    fn call(&mut self, job: &Job) -> Result<Value> {
        let stdin = self.stdin.as_mut().expect("stdin open while running");
        writeln!(stdin, "{}", job.request)?;
        stdin.flush()?;
        let mut line = String::new();
        if self.stdout.read_line(&mut line)? == 0 {
            bail!("scorer closed its output");
        }
        let v: Value = serde_json::from_str(line.trim()).context("scorer answer is not JSON")?;
        match v.get("trial_id").and_then(Value::as_u64) {
            Some(id) if id == job.trial_id => {}
            other => bail!("scorer answered trial {other:?} for {}", job.trial_id),
        }
        self.answered = true;
        if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
            bail!("{SCORER_ERROR}{e}");
        }
        Ok(v)
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        // Closing stdin is the scorer's signal to exit; kill only a straggler.
        self.stdin.take();
        let deadline = Instant::now() + EXIT_GRACE;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Pool {
    pub fn new(cmd: &[String], workers: usize) -> Pool {
        let (job_tx, job_rx) = channel::<Job>();
        let (res_tx, res_rx) = channel::<Done>();
        let job_rx = Arc::new(Mutex::new(job_rx));
        let any_answered = Arc::new(AtomicBool::new(false));
        let threads = (0..workers)
            .map(|_| {
                let rx = Arc::clone(&job_rx);
                let tx = res_tx.clone();
                let cmd = cmd.to_vec();
                let any = Arc::clone(&any_answered);
                std::thread::spawn(move || worker(&cmd, &rx, &tx, &any))
            })
            .collect();
        Pool {
            jobs: Some(job_tx),
            any_answered,
            results: res_rx,
            threads,
        }
    }

    /// Whether any scorer of this pool has answered a request.
    pub fn any_answered(&self) -> bool {
        self.any_answered.load(Ordering::Relaxed)
    }

    pub fn submit(&self, job: Job) -> Result<()> {
        self.jobs
            .as_ref()
            .expect("pool open")
            .send(job)
            .map_err(|_| anyhow!("all scorer workers have exited"))
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.jobs.take();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn is_scorer_error(e: &anyhow::Error) -> bool {
    e.to_string().starts_with(SCORER_ERROR)
}

const SCORER_ERROR: &str = "scorer error: ";

fn worker(
    cmd: &[String],
    jobs: &Mutex<Receiver<Job>>,
    results: &Sender<Done>,
    any_answered: &AtomicBool,
) {
    let mut proc: Option<Proc> = None;
    loop {
        let job = match jobs.lock().map(|rx| rx.recv()) {
            Ok(Ok(j)) => j,
            _ => return,
        };
        let start = Instant::now();
        let mut spawn_failed = false;
        let mut startup_failure = false;
        let response = (|| {
            if proc.is_none() {
                match Proc::spawn(cmd) {
                    Ok(p) => proc = Some(p),
                    Err(e) => {
                        spawn_failed = true;
                        startup_failure = true;
                        return Err(e);
                    }
                }
            }
            let p = proc.as_mut().expect("spawned");
            let r = p.call(&job);
            if p.answered {
                any_answered.store(true, Ordering::Relaxed);
            }
            if r.is_err() {
                startup_failure = !p.answered && !any_answered.load(Ordering::Relaxed);
                // A scorer that answered with an error is still healthy.
                if !(p.answered && r.as_ref().err().is_some_and(is_scorer_error)) {
                    proc = None;
                }
            }
            r
        })();
        let done = Done {
            trial_id: job.trial_id,
            response,
            wall_ms: start.elapsed().as_millis() as u64,
            spawn_failed,
            startup_failure,
        };
        if results.send(done).is_err() {
            return;
        }
    }
}
