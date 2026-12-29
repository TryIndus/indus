//! `mdload speedtest`: one running stack, a live rate ramp, and a one-screen result.
//!
//! The controller raises the source's rate step by step, samples counters once per
//! second, evaluates each step with `mdload::speed::evaluate`, retries a failed step
//! once after draining, then bisects towards the limit and confirms it with a longer hold.
use mdload::{
    Result, now_ns, save,
    speed::{Limits, Outcome, Sample, StepResult, bisect, evaluate, nice, per_core},
};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, PgPool};
use std::{
    collections::HashMap,
    io::{BufRead, Seek, SeekFrom},
    path::PathBuf,
};
use tokio::time::{self, Duration, Instant};

fn env<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

struct Config {
    out: PathBuf,
    source: String,
    target: String,
    database: Option<String>,
    kafka: bool,
    generator_only: bool,
    start_rate: u64,
    max_rate: u64,
    step_seconds: u64,
    confirm_seconds: u64,
    drain_seconds: u64,
    deadline: Instant,
    limits: Limits,
    target_cpus: f64,
    db_cpus: f64,
}

#[derive(Default, Clone, Serialize)]
struct Resources {
    cpu_avg: HashMap<String, f64>,
    cpu_max: HashMap<String, f64>,
    memory_max: HashMap<String, f64>,
}

#[derive(Serialize)]
struct Step {
    phase: &'static str,
    #[serde(flatten)]
    result: StepResult,
    resources: Resources,
    publish_ms_avg: Option<f64>,
    consume_ms_avg: Option<f64>,
    publish_batch_avg: Option<f64>,
    consume_batch_avg: Option<f64>,
    /// Write-ahead log written for each stored event. Growth here means index maintenance is
    /// getting more expensive as the tables grow.
    wal_bytes_per_event: Option<f64>,
    database_blocks_read_per_s: Option<f64>,
}

#[derive(Default, Clone, Copy)]
struct Histograms {
    publish_sum: f64,
    publish_count: f64,
    consume_sum: f64,
    consume_count: f64,
    publish_events: f64,
    consume_events: f64,
    wal_bytes: f64,
    blocks_read: f64,
}

struct Probe {
    cfg: Config,
    http: reqwest::Client,
    pool: Option<PgPool>,
    /// Rows present before the test, from `--prefill`.
    baseline: Rows,
    cursor: i64,
    stats_offset: u64,
    latest_stats: HashMap<String, (f64, f64)>,
    queue_capacity: u64,
    started: Instant,
    peak_stored_per_second: f64,
    previous: Option<Sample>,
    timeline: Vec<Value>,
}

/// Durable rows, counted separately because every event must have both.
#[derive(Default, Clone, Copy, Serialize)]
struct Rows {
    identities: i64,
    market: i64,
}

impl Rows {
    async fn count(pool: &PgPool) -> Result<Self> {
        let (identities, market) = sqlx::query_as::<_, (i64, i64)>(
            "SELECT (SELECT count(*) FROM market_data.consumed_events), \
                    (SELECT count(*) FROM market_data.quotes) + (SELECT count(*) FROM market_data.bars)",
        )
        .fetch_one(pool)
        .await?;
        Ok(Self { identities, market })
    }

    /// Events that are completely stored: an identity and a quote or bar.
    fn stored_since(self, baseline: Self) -> i64 {
        (self.identities - baseline.identities).min(self.market - baseline.market)
    }
}

enum Stop {
    Aborted(String),
}

fn metric(text: &str, name: &str) -> Option<f64> {
    text.lines().find_map(|line| {
        line.strip_prefix(&format!("{name} "))
            .and_then(|n| n.trim().parse().ok())
    })
}

impl Probe {
    async fn new(cfg: Config) -> Result<Self> {
        let pool = match &cfg.database {
            Some(url) if !cfg.generator_only => Some(
                sqlx::postgres::PgPoolOptions::new()
                    .max_connections(2)
                    .connect(url)
                    .await?,
            ),
            _ => None,
        };
        let baseline = match &pool {
            Some(pool) => Rows::count(pool).await?,
            None => Rows::default(),
        };
        let mut probe = Self {
            cfg,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .build()?,
            pool,
            baseline,
            cursor: 0,
            stats_offset: 0,
            latest_stats: HashMap::new(),
            queue_capacity: 0,
            started: Instant::now(),
            peak_stored_per_second: 0.,
            previous: None,
            timeline: Vec::new(),
        };
        probe.cursor = probe.latency_max().await?;
        Ok(probe)
    }

    async fn post(&self, path: &str, body: Value) -> Result<()> {
        self.http
            .post(format!("{}{path}", self.cfg.source))
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    async fn latency_max(&self) -> Result<i64> {
        let Some(pool) = &self.pool else { return Ok(0) };
        let sql = if self.cfg.kafka {
            "SELECT coalesce(max(offset_id),0) FROM market_data.consumed_events WHERE topic='market.quotes.v1' AND partition_id=0"
        } else {
            "SELECT coalesce(max(sequence),0) FROM market_data.direct_event_journal"
        };
        Ok(sqlx::query_scalar(sql).fetch_one(pool).await?)
    }

    /// Cumulative write-ahead log bytes and blocks read from outside shared buffers.
    async fn database_io(&self) -> (f64, f64) {
        let Some(pool) = &self.pool else {
            return (0., 0.);
        };
        sqlx::query_as(
            "SELECT wal_bytes::float8, (SELECT sum(blks_read)::float8 FROM pg_stat_database) FROM pg_stat_wal",
        )
        .fetch_one(pool)
        .await
        .unwrap_or_default()
    }

    /// Index-backed, sampled latency of rows stored since the last call, measured to the
    /// commit timestamp, which PostgreSQL takes just before the commit's final log flush.
    async fn latencies(&mut self) -> Result<Vec<f64>> {
        let Some(pool) = self.pool.clone() else {
            return Ok(Vec::new());
        };
        let max = self.latency_max().await?;
        if max <= self.cursor {
            return Ok(Vec::new());
        }
        // About 200 sampled rows per call, whatever the rate or backlog.
        let modulus = ((max - self.cursor) / 200).max(1);
        let sql = if self.cfg.kafka {
            "SELECT (extract(epoch FROM pg_xact_commit_timestamp(xmin) - occurred_at)*1000)::float8 FROM market_data.consumed_events \
             WHERE topic='market.quotes.v1' AND partition_id=0 AND offset_id > $1 AND offset_id <= $2 AND offset_id % $3 = 0"
        } else {
            "SELECT (extract(epoch FROM pg_xact_commit_timestamp(xmin) - occurred_at)*1000)::float8 \
             FROM market_data.direct_event_journal \
             WHERE sequence > $1 AND sequence <= $2 AND sequence % $3 = 0 AND topic='market.quotes.v1'"
        };
        let rows: Vec<f64> = sqlx::query_scalar(sql)
            .bind(self.cursor)
            .bind(max)
            .bind(modulus)
            .fetch_all(&pool)
            .await?;
        self.cursor = max;
        Ok(rows)
    }

    /// Reads container stats lines appended by the host wrapper since the last call.
    fn read_stats(&mut self) {
        let path = self.cfg.out.join("stats.jsonl");
        let Ok(mut file) = std::fs::File::open(&path) else {
            return;
        };
        if file.seek(SeekFrom::Start(self.stats_offset)).is_err() {
            return;
        }
        let mut reader = std::io::BufReader::new(file);
        let mut line = String::new();
        while let Ok(n) = reader.read_line(&mut line) {
            if n == 0 || !line.ends_with('\n') {
                break;
            }
            self.stats_offset += n as u64;
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                let name = v["name"].as_str().unwrap_or_default();
                let short = ["market-data", "postgres", "source", "redpanda", "sink"]
                    .into_iter()
                    .find(|k| name.contains(k));
                if let Some(short) = short {
                    self.latest_stats.insert(
                        short.into(),
                        (
                            v["cpu"].as_f64().unwrap_or(0.),
                            v["mem"].as_f64().unwrap_or(0.),
                        ),
                    );
                }
            }
            line.clear();
        }
    }

    async fn sample(
        &mut self,
        rate: u64,
    ) -> std::result::Result<(Sample, Vec<f64>, Histograms), Stop> {
        let status: Value = match self
            .http
            .get(format!("{}/status", self.cfg.source))
            .send()
            .await
        {
            Ok(r) => r.json().await.unwrap_or(Value::Null),
            Err(e) => return Err(Stop::Aborted(format!("load generator unreachable: {e}"))),
        };
        if status["running"] == false {
            let reason = std::fs::read_to_string(self.cfg.out.join("abort.txt"))
                .unwrap_or_else(|_| "load generator stopped".into());
            return Err(Stop::Aborted(reason.trim().into()));
        }
        let mut sample = Sample {
            at: self.started.elapsed().as_secs_f64(),
            sent: status["sent"].as_u64().unwrap_or(0),
            unsent: status["unsent"].as_u64().unwrap_or(0),
            outbox: status["outbox"].as_u64().unwrap_or(0),
            generator_stall_ms: status["stall_ms"].as_f64().unwrap_or(0.),
            ..Sample::default()
        };
        let mut hist = Histograms::default();
        if !self.cfg.generator_only {
            let text = match self
                .http
                .get(format!("{}/metrics", self.cfg.target))
                .send()
                .await
            {
                Ok(r) => r.text().await.unwrap_or_default(),
                Err(_) => String::new(),
            };
            if text.is_empty() {
                return Err(Stop::Aborted("market-data metrics unreachable".into()));
            }
            let m = |name: &str| metric(&text, name).unwrap_or(0.);
            sample.accepted = m("market_published_events_total") as u64;
            sample.stored = m("market_persisted_events_total") as u64;
            sample.duplicates = m("market_duplicate_events_total") as u64;
            sample.rejected = m("market_rejected_events_total") as u64;
            sample.retries = m("market_publish_retries_total") as u64;
            sample.reconnects = m("market_upstream_reconnects_total") as u64;
            sample.queue_depth = m("market_ingest_queue_depth") as u64;
            self.queue_capacity = m("market_ingest_queue_capacity") as u64;
            hist = Histograms {
                publish_sum: m("market_publish_duration_seconds_sum"),
                publish_count: m("market_publish_duration_seconds_count"),
                consume_sum: m("market_consume_persist_duration_seconds_sum"),
                consume_count: m("market_consume_persist_duration_seconds_count"),
                publish_events: m("market_publish_batch_size_sum"),
                consume_events: m("market_consume_batch_size_sum"),
                ..Histograms::default()
            };
            (hist.wal_bytes, hist.blocks_read) = self.database_io().await;
        }
        let latencies = self.latencies().await.unwrap_or_default();
        self.read_stats();
        if let Some(prev) = self.previous {
            let dt = (sample.at - prev.at).max(1e-3);
            let stored = sample.stored.saturating_sub(prev.stored) as f64 / dt;
            self.peak_stored_per_second = self.peak_stored_per_second.max(stored);
            let sent = sample.sent.saturating_sub(prev.sent) as f64 / dt;
            let p99 = mdload::percentiles(latencies.clone()).p99;
            let cpu = |k: &str| self.latest_stats.get(k).map(|v| v.0).unwrap_or(0.);
            if self.cfg.generator_only {
                println!(
                    "  target {:>7}/s | sent {:>7.0}/s | outbox {:>6} | generator cpu {:>4.0}%",
                    group(rate),
                    sent,
                    sample.outbox,
                    cpu("source")
                );
            } else {
                println!(
                    "  target {:>7}/s | sent {:>7.0}/s | stored {:>7.0}/s | backlog {:>7} | p99 {:>6} | cpu svc {:>4.0}% db {:>4.0}% gen {:>4.0}%",
                    group(rate),
                    sent,
                    stored,
                    sample.backlog(),
                    if p99 > 0. {
                        format!("{p99:.0} ms")
                    } else {
                        "-".into()
                    },
                    cpu("market-data"),
                    cpu("postgres"),
                    cpu("source"),
                );
            }
            self.timeline.push(json!({"at_s":sample.at,"at_ns":now_ns(),"rate":rate,"sent_per_s":sent,"stored_per_s":stored,"backlog":sample.backlog(),"queue_depth":sample.queue_depth,"outbox":sample.outbox,"latency_p99_ms":p99,"latency_samples":latencies.len(),"stats":self.latest_stats}));
        }
        self.previous = Some(sample);
        Ok((sample, latencies, hist))
    }

    /// Holds `rate` for `seconds`, then evaluates the settled part of the window.
    async fn step(
        &mut self,
        phase: &'static str,
        rate: u64,
        seconds: u64,
    ) -> std::result::Result<Step, Stop> {
        println!("\n▶ {phase}: {} events/s for {seconds}s", group(rate));
        self.post("/rate", json!({"rate":rate}))
            .await
            .map_err(|e| Stop::Aborted(format!("could not set rate: {e}")))?;
        let settle = (seconds / 3).clamp(2, 5);
        let mut window = Vec::new();
        let mut latencies = Vec::new();
        let mut resources = Resources::default();
        let mut cpu_sums: HashMap<String, (f64, f64)> = HashMap::new();
        let mut hist_start = None;
        let mut hist_end = Histograms::default();
        let mut tick = time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        tick.tick().await;
        for second in 1..=seconds {
            tick.tick().await;
            let (sample, observed, hist) = self.sample(rate).await?;
            if second >= settle {
                window.push(sample);
                latencies.extend(observed);
                hist_start.get_or_insert(hist);
                hist_end = hist;
                for (name, (cpu, mem)) in &self.latest_stats {
                    let c = resources.cpu_max.entry(name.clone()).or_default();
                    *c = c.max(*cpu);
                    let sum = cpu_sums.entry(name.clone()).or_default();
                    sum.0 += *cpu;
                    sum.1 += 1.;
                    let m = resources.memory_max.entry(name.clone()).or_default();
                    *m = m.max(*mem);
                }
            }
        }
        resources.cpu_avg = cpu_sums
            .into_iter()
            .map(|(name, (sum, count))| (name, sum / count))
            .collect();
        let result = evaluate(
            rate,
            &window,
            latencies,
            self.cfg.generator_only,
            self.cfg.limits,
        );
        let avg = |sum: f64, count: f64| (count > 0.).then(|| sum / count * 1000.);
        let h0 = hist_start.unwrap_or_default();
        let ratio = |sum: f64, count: f64| (count > 0.).then(|| sum / count);
        let stored = result.stored_rate * result.seconds;
        let seconds = result.seconds;
        let step = Step {
            phase,
            publish_ms_avg: avg(
                hist_end.publish_sum - h0.publish_sum,
                hist_end.publish_count - h0.publish_count,
            ),
            consume_ms_avg: avg(
                hist_end.consume_sum - h0.consume_sum,
                hist_end.consume_count - h0.consume_count,
            ),
            publish_batch_avg: ratio(
                hist_end.publish_events - h0.publish_events,
                hist_end.publish_count - h0.publish_count,
            ),
            consume_batch_avg: ratio(
                hist_end.consume_events - h0.consume_events,
                hist_end.consume_count - h0.consume_count,
            ),
            wal_bytes_per_event: ratio(hist_end.wal_bytes - h0.wal_bytes, stored),
            database_blocks_read_per_s: ratio(hist_end.blocks_read - h0.blocks_read, seconds),
            result,
            resources,
        };
        match step.result.outcome {
            Outcome::Pass if self.cfg.generator_only => println!(
                "  ✓ sustained {}/s (generated {:.0}/s)",
                group(rate),
                step.result.sent_rate
            ),
            Outcome::Pass => println!(
                "  ✓ sustained {}/s (stored {:.0}/s, p99 {:.0} ms)",
                group(rate),
                step.result.stored_rate,
                step.result.latency_ms.p99
            ),
            _ => println!("  ✗ not sustained: {}", step.result.reasons.join("; ")),
        }
        Ok(step)
    }

    /// Pauses the source until every sent event is accounted for.
    async fn drain(&mut self) -> std::result::Result<f64, Stop> {
        self.post("/rate", json!({"rate":0}))
            .await
            .map_err(|e| Stop::Aborted(format!("could not pause: {e}")))?;
        let start = Instant::now();
        println!("  draining backlog…");
        loop {
            time::sleep(Duration::from_secs(1)).await;
            let (sample, _, _) = self.sample(0).await?;
            let done = sample.outbox == 0 && (self.cfg.generator_only || sample.backlog() <= 0);
            if done {
                let seconds = start.elapsed().as_secs_f64();
                println!("  drained in {seconds:.0}s");
                return Ok(seconds);
            }
            if start.elapsed().as_secs() >= self.cfg.drain_seconds {
                return Err(Stop::Aborted(format!(
                    "backlog of {} events did not drain within {}s",
                    sample.backlog(),
                    self.cfg.drain_seconds
                )));
            }
        }
    }
}

/// Serial single-row commits per second: one connection, one durable commit at a time.
/// This is the machine's own speed for the operation the pipeline depends on, so
/// results from different machines can be compared relative to it.
async fn calibrate(url: &str, seconds: u64) -> Result<f64> {
    let mut db = PgConnection::connect(url).await?;
    sqlx::query("CREATE SCHEMA mdload_calibration")
        .execute(&mut db)
        .await?;
    sqlx::query(
        "CREATE TABLE mdload_calibration.commits (id bigserial PRIMARY KEY, payload text NOT NULL)",
    )
    .execute(&mut db)
    .await?;
    let payload = "x".repeat(200);
    let start = Instant::now();
    let mut commits = 0u64;
    while start.elapsed() < Duration::from_secs(seconds) {
        sqlx::query("INSERT INTO mdload_calibration.commits (payload) VALUES ($1)")
            .bind(&payload)
            .execute(&mut db)
            .await?;
        commits += 1;
    }
    let rate = commits as f64 / start.elapsed().as_secs_f64();
    sqlx::query("DROP SCHEMA mdload_calibration CASCADE")
        .execute(&mut db)
        .await?;
    db.close().await?;
    Ok(rate)
}

fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn bottleneck(cfg: &Config, step: &Step, queue_capacity: u64) -> String {
    let r = &step.result;
    if r.outcome == Outcome::GeneratorLimited {
        return "the load generator (result is a lower bound for the service)".into();
    }
    let cpu = |k: &str| step.resources.cpu_max.get(k).copied().unwrap_or(0.);
    if cfg.target_cpus > 0. && cpu("market-data") >= cfg.target_cpus * 90. {
        return format!(
            "market-data CPU ({:.0}% of {} cores)",
            cpu("market-data"),
            cfg.target_cpus
        );
    }
    if cfg.db_cpus > 0. && cpu("postgres") >= cfg.db_cpus * 90. {
        return format!(
            "PostgreSQL CPU ({:.0}% of {} cores)",
            cpu("postgres"),
            cfg.db_cpus
        );
    }
    let queue_full = queue_capacity > 0 && r.queue_depth_max * 10 >= queue_capacity * 9;
    if queue_full && !cfg.kafka {
        return "database writes: the ingest queue is full while batches commit one at a time behind the journal lock".into();
    }
    if queue_full {
        return "Kafka publication: the ingest queue is full while batches are published one transaction at a time".into();
    }
    if cfg.kafka && r.accepted_rate >= 0.97 * r.sent_rate && r.stored_rate < 0.97 * r.sent_rate {
        return "the Kafka consumer: Kafka accepts events faster than batches are persisted".into();
    }
    if r.reasons.iter().any(|x| x.contains("latency")) && r.reasons.len() == 1 {
        return "latency: throughput kept up but p99 crossed the limit".into();
    }
    "not determined from these signals; see the step metrics".into()
}

pub async fn run() -> Result<()> {
    let out = PathBuf::from(env("MDLOAD_OUT", "/run-output".to_string()));
    let max_minutes: u64 = env("MDLOAD_MAX_MINUTES", 15);
    let cfg = Config {
        out: out.clone(),
        source: env("MDLOAD_SOURCE", "http://source:8090".to_string()),
        target: env("MDLOAD_TARGET", "http://market-data:8081".to_string()),
        database: std::env::var("DATABASE_URL").ok(),
        kafka: env("MDLOAD_TRANSPORT", "postgres".to_string()) == "kafka",
        generator_only: env("MDLOAD_GENERATOR_ONLY", false),
        start_rate: env("MDLOAD_START_RATE", 200u64).max(1),
        max_rate: env("MDLOAD_MAX_RATE", 50_000u64),
        step_seconds: env("MDLOAD_STEP_SECONDS", 15u64).max(6),
        confirm_seconds: env("MDLOAD_CONFIRM_SECONDS", 90u64).max(6),
        drain_seconds: env("MDLOAD_DRAIN_SECONDS", 60),
        deadline: Instant::now() + Duration::from_secs(max_minutes * 60),
        limits: Limits {
            p99_ms: env("MDLOAD_P99_MS", 1000.),
            ..Limits::default()
        },
        target_cpus: env("MDLOAD_TARGET_CPUS", 2.),
        db_cpus: env("MDLOAD_DB_CPUS", 2.),
    };
    let plan = json!({
        "seed": env("MDLOAD_SEED", 42u64),
        "symbols": env("MDLOAD_SYMBOL_COUNT", 200usize),
        "hot": env("MDLOAD_HOT", false),
        "frame_max": env("MDLOAD_FRAME_MAX", 10usize),
        "bar_percent": env("MDLOAD_BAR_PERCENT", 5u64),
    });
    let mut probe = Probe::new(cfg).await?;
    let serial_commits = match &probe.cfg.database {
        Some(url) if !probe.cfg.generator_only => {
            println!("Calibrating: serial database commits on this machine…");
            let rate = calibrate(url, env("MDLOAD_CALIBRATION_SECONDS", 5u64).max(1)).await?;
            println!("  {rate:.0} commits/s on one connection");
            Some(rate)
        }
        _ => None,
    };
    probe.cfg.deadline = Instant::now() + Duration::from_secs(max_minutes * 60);
    probe.post("/speedtest", plan.clone()).await?;
    let started_ns = now_ns();
    if probe.baseline.identities > 0 {
        println!(
            "Database pre-filled with {} events",
            group(probe.baseline.identities as u64)
        );
    }
    let cfg = &probe.cfg;
    println!(
        "Market-data speed test: {} transport{}, ramp from {}/s up to {}/s, {}s steps, p99 limit {:.0} ms",
        if cfg.kafka {
            "Kafka"
        } else {
            "PostgreSQL direct"
        },
        if cfg.generator_only {
            " (generator only, no service)"
        } else {
            ""
        },
        group(cfg.start_rate),
        group(cfg.max_rate),
        cfg.step_seconds,
        cfg.limits.p99_ms
    );

    let mut steps: Vec<Step> = Vec::new();
    let mut best: Option<usize> = None;
    let mut first_fail: Option<usize> = None;
    let mut ending = String::new();
    let step_seconds = probe.cfg.step_seconds;
    let confirm_seconds = probe.cfg.confirm_seconds;
    let outcome: std::result::Result<(), Stop> = async {
        // A failed step is retried once after a drain, so one noisy step cannot end the test.
        async fn attempt(
            probe: &mut Probe,
            steps: &mut Vec<Step>,
            phase: &'static str,
            rate: u64,
            seconds: u64,
        ) -> std::result::Result<usize, Stop> {
            let step = probe.step(phase, rate, seconds).await?;
            steps.push(step);
            if steps.last().unwrap().result.outcome == Outcome::Fail {
                probe.drain().await?;
                let retry = probe.step("retry", rate, seconds).await?;
                steps.push(retry);
            }
            Ok(steps.len() - 1)
        }
        let mut rate = nice(probe.cfg.start_rate);
        loop {
            if Instant::now() >= probe.cfg.deadline {
                ending = "time limit reached during the ramp".into();
                return Ok(());
            }
            let index = attempt(&mut probe, &mut steps, "ramp", rate, step_seconds).await?;
            match steps[index].result.outcome {
                Outcome::Pass => {
                    best = Some(index);
                    if rate >= probe.cfg.max_rate {
                        ending =
                            "reached the configured maximum rate without finding a limit".into();
                        return Ok(());
                    }
                    rate = nice((rate * 2).min(probe.cfg.max_rate));
                }
                Outcome::GeneratorLimited => {
                    first_fail = Some(index);
                    ending = "the load generator topped out before the service did".into();
                    return Ok(());
                }
                Outcome::Fail => {
                    first_fail = Some(index);
                    break;
                }
            }
        }
        while let (Some(b), Some(f)) = (best, first_fail) {
            let Some(mid) = bisect(steps[b].result.rate, steps[f].result.rate) else {
                break;
            };
            if Instant::now() >= probe.cfg.deadline {
                ending = "time limit reached while narrowing".into();
                return Ok(());
            }
            probe.drain().await?;
            let index = attempt(&mut probe, &mut steps, "narrow", mid, step_seconds).await?;
            match steps[index].result.outcome {
                Outcome::Pass => best = Some(index),
                _ => first_fail = Some(index),
            }
        }
        // Confirm the best rate with a hold long enough to span several PostgreSQL checkpoints,
        // which short steps can miss. Step down 10% until a rate holds.
        let mut confirm_rate = best.map(|b| steps[b].result.rate);
        let mut confirm_tries = 0;
        while let Some(rate) = confirm_rate {
            probe.drain().await?;
            let step = probe.step("confirm", rate, confirm_seconds).await?;
            let passed = step.result.outcome == Outcome::Pass;
            steps.push(step);
            if passed {
                best = Some(steps.len() - 1);
                ending = "limit found".into();
                return Ok(());
            }
            first_fail = Some(steps.len() - 1);
            confirm_tries += 1;
            let lower = nice(rate * 9 / 10);
            let retry = confirm_tries < 10 && lower < rate && lower >= probe.cfg.start_rate;
            confirm_rate = retry.then_some(lower);
            if confirm_rate.is_none() {
                ending = format!(
                    "no rate held for the {}s confirmation (last tried {}/s)",
                    confirm_seconds,
                    group(rate)
                );
                best = None;
            }
        }
        if ending.is_empty() {
            ending = "no rate was sustained, including the starting rate".into();
        }
        Ok(())
    }
    .await;
    if let Err(Stop::Aborted(reason)) = &outcome {
        ending = format!("aborted: {reason}");
    }

    // Final accounting after a bounded drain.
    let drained = if outcome.is_ok() {
        probe.drain().await.ok()
    } else {
        None
    };
    let _ = probe.post("/stop", json!({})).await;
    let last = probe.previous.unwrap_or_default();
    let durable_rows: Option<i64> = match &probe.pool {
        Some(pool) => Rows::count(pool)
            .await
            .ok()
            .map(|rows| rows.stored_since(probe.baseline)),
        None => None,
    };
    let lost = durable_rows.map(|rows| last.sent as i64 - rows);

    let cfg = &probe.cfg;
    let best_step = best.map(|b| &steps[b]);
    let fail_step = first_fail.map(|f| &steps[f]);
    let cpu_avg = |s: &Step, name: &str| s.resources.cpu_avg.get(name).copied().unwrap_or(0.);
    let unit = if cfg.generator_only {
        "generated"
    } else {
        "stored"
    };
    println!("\n══════════════════════ Speed test result ══════════════════════");
    match best_step {
        Some(s) => {
            let measured = if cfg.generator_only {
                s.result.sent_rate
            } else {
                s.result.stored_rate
            };
            println!(
                "  Max sustained throughput : {} events/s requested, {:.0}/s {unit}",
                group(s.result.rate),
                measured
            );
            if !cfg.generator_only {
                println!(
                    "  Latency at that rate     : p50 {:.0} ms · p95 {:.0} ms · p99 {:.0} ms ({} samples)",
                    s.result.latency_ms.p50,
                    s.result.latency_ms.p95,
                    s.result.latency_ms.p99,
                    s.result.latency_ms.count
                );
                let service_cpu = cpu_avg(s, "market-data");
                if let Some(rate) = per_core(measured, service_cpu) {
                    println!(
                        "  Service efficiency       : {rate:.0} events/s per core used ({service_cpu:.0}% of one core on average)"
                    );
                }
                if let Some(serial) = serial_commits.filter(|v| *v > 0.) {
                    println!(
                        "  Against this machine     : {:.2} events stored per serial database commit ({serial:.0} commits/s)",
                        measured / serial
                    );
                }
            }
        }
        None => println!(
            "  Max sustained throughput : none (below {} events/s)",
            group(cfg.start_rate)
        ),
    }
    if !cfg.generator_only {
        println!(
            "  Peak 1-second store rate : {:.0} events/s",
            probe.peak_stored_per_second
        );
    }
    if let Some(f) = fail_step {
        println!(
            "  Gave out at              : {} events/s — {}",
            group(f.result.rate),
            f.result.reasons.join("; ")
        );
        println!(
            "  Likely bottleneck        : {}",
            bottleneck(cfg, f, probe.queue_capacity)
        );
    }
    println!("  How it ended             : {ending}");
    match (durable_rows, lost) {
        (Some(rows), Some(lost)) => println!(
            "  Data check               : {} sent, {} stored, {} unaccounted{}",
            group(last.sent),
            group(rows as u64),
            lost,
            if drained.is_none() {
                " (backlog had not drained)"
            } else {
                ""
            }
        ),
        _ if cfg.generator_only => println!(
            "  Data check               : n/a in generator-only mode ({} sent)",
            group(last.sent)
        ),
        _ => println!("  Data check               : unavailable"),
    }
    println!("  Unsent by the generator  : {}", group(last.unsent));
    let shown = std::env::var("MDLOAD_HOST_RUN_DIR").unwrap_or_else(|_| out.display().to_string());
    println!("  Results                  : {shown}");
    println!("═══════════════════════════════════════════════════════════════");

    let summary = json!({
        "started_ns": started_ns,
        "finished_ns": now_ns(),
        "transport": if cfg.kafka { "kafka" } else { "postgres" },
        "generator_only": cfg.generator_only,
        "plan": plan,
        "limits": cfg.limits,
        "calibration": {"serial_commits_per_s": serial_commits},
        "max_sustained": best_step.map(|s| json!({
            "rate": s.result.rate,
            "hold_seconds": s.result.seconds,
            "stored_per_s": s.result.stored_rate,
            "sent_per_s": s.result.sent_rate,
            "latency_ms": s.result.latency_ms,
            "service_cpu_avg_percent": cpu_avg(s, "market-data"),
            "database_cpu_avg_percent": cpu_avg(s, "postgres"),
            "stored_per_s_per_service_core": per_core(s.result.stored_rate, cpu_avg(s, "market-data")),
            "stored_per_serial_commit": serial_commits.filter(|v| *v > 0.).map(|v| s.result.stored_rate / v),
        })),
        "peak_stored_per_second": probe.peak_stored_per_second,
        "first_failure": fail_step.map(|f| json!({"rate": f.result.rate, "reasons": f.result.reasons, "bottleneck": bottleneck(cfg, f, probe.queue_capacity)})),
        "ending": ending,
        "sent": last.sent,
        "unsent": last.unsent,
        "durable_rows": durable_rows,
        "unaccounted": lost,
        "drained": drained.is_some(),
        "queue_capacity": probe.queue_capacity,
        "environment": {
            "profile": std::env::var("MDLOAD_PROFILE").ok(),
            "db_latency_ms": std::env::var("MDLOAD_LATENCY_MS").ok(),
            "target_cpus": cfg.target_cpus,
            "db_cpus": cfg.db_cpus,
            "prefilled_events": probe.baseline.identities,
        },
        "steps": steps,
    });
    save(&out.join("speedtest.json"), &summary)?;
    let timeline: Vec<String> = probe.timeline.iter().map(|v| v.to_string()).collect();
    std::fs::write(
        out.join("speedtest-timeline.jsonl"),
        timeline.join("\n") + "\n",
    )?;
    if outcome.is_err() {
        std::process::exit(2);
    }
    Ok(())
}

/// Null consumer for `--generator-only`: subscribes like the service and discards frames.
pub async fn sink() -> Result<()> {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let base = env("MDLOAD_SOURCE_WS", "ws://source:8090".to_string());
    let symbols: Vec<String> = std::env::var("MDLOAD_SYMBOLS")?
        .split(',')
        .map(str::to_owned)
        .collect();
    let feeds = [
        (
            "stocks",
            symbols
                .iter()
                .filter(|s| !s.contains('/'))
                .cloned()
                .collect::<Vec<_>>(),
        ),
        (
            "crypto",
            symbols
                .iter()
                .filter(|s| s.contains('/'))
                .cloned()
                .collect::<Vec<_>>(),
        ),
    ];
    let mut tasks = tokio::task::JoinSet::new();
    for (path, list) in feeds {
        if list.is_empty() {
            continue;
        }
        let url = format!("{base}/{path}");
        tasks.spawn(async move {
            loop {
                if let Ok((mut socket, _)) = connect_async(url.as_str()).await {
                    let _ = socket
                        .send(Message::Text(
                            json!({"action":"auth","key":"sink","secret":"sink"})
                                .to_string()
                                .into(),
                        ))
                        .await;
                    let _ = socket
                        .send(Message::Text(
                            json!({"action":"subscribe","bars":list,"quotes":list})
                                .to_string()
                                .into(),
                        ))
                        .await;
                    while let Some(Ok(_)) = socket.next().await {}
                }
                time::sleep(Duration::from_millis(500)).await;
            }
        });
    }
    while tasks.join_next().await.is_some() {}
    Ok(())
}
