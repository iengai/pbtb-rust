//! Resident scorer workers. Each worker thread owns one scorer process,
//! which loads its data once and then answers one JSONL request per line.
//! A scorer that dies or answers garbage fails that trial and is restarted
//! for the next one.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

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
}

pub struct Pool {
    jobs: Option<Sender<Job>>,
    pub results: Receiver<Done>,
    threads: Vec<JoinHandle<()>>,
}

struct Proc {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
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
            stdin,
            stdout,
        })
    }

    fn call(&mut self, job: &Job) -> Result<Value> {
        writeln!(self.stdin, "{}", job.request)?;
        self.stdin.flush()?;
        let mut line = String::new();
        if self.stdout.read_line(&mut line)? == 0 {
            bail!("scorer closed its output");
        }
        let v: Value = serde_json::from_str(line.trim()).context("scorer answer is not JSON")?;
        match v.get("trial_id").and_then(Value::as_u64) {
            Some(id) if id == job.trial_id => {}
            other => bail!("scorer answered trial {other:?} for {}", job.trial_id),
        }
        if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
            bail!("scorer error: {e}");
        }
        Ok(v)
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        // Closing stdin is the scorer's signal to exit; kill only a straggler.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Pool {
    pub fn new(cmd: &[String], workers: usize) -> Pool {
        let (job_tx, job_rx) = channel::<Job>();
        let (res_tx, res_rx) = channel::<Done>();
        let job_rx = Arc::new(Mutex::new(job_rx));
        let threads = (0..workers)
            .map(|_| {
                let rx = Arc::clone(&job_rx);
                let tx = res_tx.clone();
                let cmd = cmd.to_vec();
                std::thread::spawn(move || worker(&cmd, &rx, &tx))
            })
            .collect();
        Pool {
            jobs: Some(job_tx),
            results: res_rx,
            threads,
        }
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

fn worker(cmd: &[String], jobs: &Mutex<Receiver<Job>>, results: &Sender<Done>) {
    let mut proc: Option<Proc> = None;
    loop {
        let job = match jobs.lock().map(|rx| rx.recv()) {
            Ok(Ok(j)) => j,
            _ => return,
        };
        let start = Instant::now();
        let response = (|| {
            if proc.is_none() {
                proc = Some(Proc::spawn(cmd)?);
            }
            let r = proc.as_mut().expect("spawned").call(&job);
            if r.is_err() {
                proc = None;
            }
            r
        })();
        let done = Done {
            trial_id: job.trial_id,
            response,
            wall_ms: start.elapsed().as_millis() as u64,
        };
        if results.send(done).is_err() {
            return;
        }
    }
}
