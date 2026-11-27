use chrono::{DateTime, SecondsFormat, Utc};
use indus_market_data::{
    event::NormalizedEvent,
    provider::{FeedKind, parse_message},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

pub mod speed;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub const EVENT_CAP: u64 = 20_000_000;
pub fn now_ns() -> u64 {
    Utc::now().timestamp_nanos_opt().unwrap() as u64
}
pub fn append(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    file.write_all(&bytes)?;
    Ok(())
}
pub fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    std::fs::write(path, serde_json::to_vec_pretty(value)?)?;
    Ok(())
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Plan {
    pub seed: u64,
    pub epoch_ns: u64,
    pub rate: u64,
    pub seconds: u64,
    pub warmup: u64,
    pub symbols: usize,
    pub hot: bool,
    pub historical: bool,
    pub bar_percent: u64,
    pub frame_max: usize,
    pub fault: String,
}
impl Default for Plan {
    fn default() -> Self {
        Self {
            seed: 42,
            epoch_ns: now_ns(),
            rate: 50,
            seconds: 60,
            warmup: 0,
            symbols: 200,
            hot: false,
            historical: false,
            bar_percent: 5,
            frame_max: 10,
            fault: String::new(),
        }
    }
}
impl Plan {
    pub fn validate(&self) -> Result<()> {
        if self.rate == 0
            || self.seconds == 0
            || self
                .rate
                .checked_mul(self.seconds)
                .is_none_or(|n| n > EVENT_CAP)
            || !(2..=2000).contains(&self.symbols)
            || !(1..=1000).contains(&self.frame_max)
            || self.bar_percent > 100
            || self.warmup >= self.seconds
        {
            return Err("invalid plan or 20M event cap exceeded".into());
        }
        Ok(())
    }
    pub fn symbols(&self) -> Vec<String> {
        let equities = self.symbols * 4 / 5;
        (0..self.symbols)
            .map(|i| {
                if i == 0 {
                    "AAPL".into()
                } else if i < equities {
                    format!("SYN{i:04}")
                } else if i == equities {
                    "BTC/USD".into()
                } else {
                    format!("SYC{:04}/USD", i - equities)
                }
            })
            .collect()
    }
}
fn hash(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}
pub struct Generator {
    pub plan: Plan,
    symbols: Vec<String>,
    cdf: Vec<f64>,
    bars: HashMap<usize, i64>,
}
impl Generator {
    pub fn new(plan: Plan) -> Self {
        let symbols = plan.symbols();
        let mut total = 0.;
        let mut cdf: Vec<f64> = (1..=symbols.len())
            .map(|i| {
                total += 1. / (i as f64).powf(1.2);
                total
            })
            .collect();
        for x in &mut cdf {
            *x /= total;
        }
        Self {
            plan,
            symbols,
            cdf,
            bars: HashMap::new(),
        }
    }
    // Call in sequence order, including scheduled events which are never sent.
    pub fn event(&mut self, seq: u64) -> Value {
        let base_ns = self.plan.epoch_ns + seq * 1_000_000_000 / self.plan.rate;
        self.event_at(seq, base_ns, base_ns + seq)
    }
    /// Builds event `seq` for an explicit schedule time. `minute_ns` selects the bar minute;
    /// `quote_ns` is the quote timestamp and must be unique per event for unique identities.
    pub fn event_at(&mut self, seq: u64, minute_ns: u64, quote_ns: u64) -> Value {
        let random = hash(seq ^ self.plan.seed);
        let index = if self.plan.hot {
            self.cdf
                .partition_point(|x| *x < (random as f64 / u64::MAX as f64))
                .min(self.symbols.len() - 1)
        } else {
            (random % self.symbols.len() as u64) as usize
        };
        let symbol = &self.symbols[index];
        let epoch = DateTime::from_timestamp_nanos(self.plan.epoch_ns as i64);
        let minute = minute_ns as i64 / 60_000_000_000;
        let previous = self.bars.get(&index).copied();
        let candidate = hash(random) % 100 < self.plan.bar_percent;
        let bar_minute = if self.plan.historical {
            previous.unwrap_or(minute) - 1
        } else {
            minute
        };
        let bar = candidate
            && (self.plan.historical || previous != Some(minute))
            && bar_minute >= epoch.timestamp() / 60 - 30 * 24 * 60;
        let price = 100. + (random % 1000) as f64 / 100.;
        if bar {
            self.bars.insert(index, bar_minute);
            json!({"T":"b","S":symbol,"t":DateTime::<Utc>::from_timestamp(bar_minute * 60,0).unwrap().to_rfc3339_opts(SecondsFormat::Nanos,true),
                "o":format!("{price:.6}"),"h":format!("{:.6}",price+1.),"l":format!("{:.6}",price-1.),"c":format!("{price:.6}"),"v":100,"n":10,"vw":format!("{price:.6}"),"i":seq})
        } else {
            json!({"T":"q","S":symbol,"t":DateTime::from_timestamp_nanos(quote_ns as i64).to_rfc3339_opts(SecondsFormat::Nanos,true),
                "bp":format!("{price:.6}"),"ap":format!("{:.6}",price+0.01),"bs":10,"as":20,"c":["R"],"z":"C","i":seq})
        }
    }
}
// Fault payload mutation is shared with reconciliation; normal stages are unchanged.
pub fn mutate_wire_event(plan: &Plan, event: &mut Value) {
    if event["i"].as_u64() != Some(plan.rate * 10 + 1) {
        return;
    }
    if plan.fault == "F8" {
        event["T"] = json!("q");
        event["bp"] = json!({"invalid":true});
    }
    if plan.fault == "F9" {
        event["T"] = json!("q");
        event["bp"] = json!(200);
        event["ap"] = json!(100);
        event["bs"] = json!(10);
        event["as"] = json!(10);
    }
}
pub fn normalized(event: &Value) -> Result<NormalizedEvent> {
    let feed = if event["S"].as_str().ok_or("missing symbol")?.contains('/') {
        FeedKind::Crypto
    } else {
        FeedKind::Equity
    };
    Ok(parse_message(&format!("[{event}]"), feed)?.remove(0))
}
// Indexed by global sequence: zero means unsent. Exactly eight bytes per scheduled event.
pub struct Ledger(File);
impl Ledger {
    pub fn create(path: &Path, count: u64) -> Result<Self> {
        if count > EVENT_CAP {
            return Err("ledger cap exceeded".into());
        }
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(path)?;
        file.set_len(count * 8)?;
        Ok(Self(file))
    }
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self(File::open(path)?))
    }
    pub fn sent(&mut self, seq: u64, at: u64) -> Result<()> {
        if seq == 0 || seq > self.0.metadata()?.len() / 8 || at == 0 {
            return Err("invalid ledger record".into());
        }
        self.0.seek(SeekFrom::Start((seq - 1) * 8))?;
        self.0.write_all(&at.to_le_bytes())?;
        Ok(())
    }
    pub fn read(&mut self) -> Result<Vec<u64>> {
        self.0.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        self.0.read_to_end(&mut bytes)?;
        if bytes.len() % 8 != 0 {
            return Err("truncated ledger".into());
        }
        Ok(bytes
            .chunks_exact(8)
            .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
            .collect())
    }
}
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Percentiles {
    pub count: usize,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}
pub fn percentiles(mut values: Vec<f64>) -> Percentiles {
    values.retain(|v| v.is_finite());
    values.sort_by(f64::total_cmp);
    if values.is_empty() {
        return Percentiles::default();
    }
    let at = |p: f64| values[((values.len() as f64 * p).ceil() as usize).saturating_sub(1)];
    Percentiles {
        count: values.len(),
        p50: at(0.5),
        p95: at(0.95),
        p99: at(0.99),
        max: *values.last().unwrap(),
    }
}
pub fn slope(points: &[(f64, f64)]) -> f64 {
    if points.len() < 2 {
        return f64::NAN;
    }
    let n = points.len() as f64;
    let mx = points.iter().map(|v| v.0).sum::<f64>() / n;
    let my = points.iter().map(|v| v.1).sum::<f64>() / n;
    points.iter().map(|(x, y)| (x - mx) * (y - my)).sum::<f64>()
        / points.iter().map(|(x, _)| (x - mx).powi(2)).sum::<f64>()
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Plateau {
    pub sent_fraction: f64,
    pub unsent: u64,
    pub lateness_p99_ms: f64,
    pub durable_fraction: f64,
    pub backlog_slope: f64,
    pub insert_p99_ms: f64,
    pub lag_ok: bool,
    pub resource_ok: bool,
    pub exact: bool,
    pub telemetry_gap_seconds: f64,
    pub generator_saturated: bool,
}
impl Plateau {
    pub fn verdict(&self, rate: u64) -> &'static str {
        if self.generator_saturated {
            "INVALID"
        } else if self.sent_fraction >= 0.98
            && self.unsent == 0
            && self.lateness_p99_ms < 50.
            && self.durable_fraction >= 0.98
            && self.backlog_slope < rate as f64 * 0.01
            && self.insert_p99_ms < 1000.
            && self.lag_ok
            && self.resource_ok
            && self.exact
            && self.telemetry_gap_seconds <= 5.
        {
            "PASS"
        } else {
            "FAIL"
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generator_is_deterministic_valid_and_unique_for_100k_events() {
        for historical in [false, true] {
            let plan = Plan {
                epoch_ns: 1_793_635_200_000_000_000,
                historical,
                ..Plan::default()
            };
            let mut a = Generator::new(plan.clone());
            let mut b = Generator::new(plan);
            let mut ids = std::collections::HashSet::new();
            for seq in 1..=100_000 {
                let value = a.event(seq);
                assert_eq!(value, b.event(seq));
                let event = normalized(&value).unwrap();
                assert!(ids.insert(event.envelope().unwrap().event_id.clone()));
                assert!(event.symbol().len() <= 20);
                assert!(seq < i64::MAX as u64);
                match event {
                    NormalizedEvent::Quote(q) => {
                        assert!(
                            q.ask_price.parse::<f64>().unwrap()
                                >= q.bid_price.parse::<f64>().unwrap()
                        );
                        assert!(
                            q.bid_size.parse::<f64>().unwrap() >= 0.
                                && q.ask_size.parse::<f64>().unwrap() >= 0.
                        );
                        assert!(q.tape.len() <= 8);
                        for price in [q.bid_price, q.ask_price] {
                            assert!(price.split('.').nth(1).unwrap_or("").len() <= 6);
                        }
                    }
                    NormalizedEvent::Bar(b) => {
                        assert!(b.volume.parse::<f64>().unwrap() >= 0.);
                        assert_eq!(b.window_start.unwrap().seconds % 60, 0);
                    }
                }
            }
        }
    }
    #[test]
    fn speed_test_timestamps_give_unique_valid_events_at_any_rate() {
        let mut generator = Generator::new(Plan {
            epoch_ns: 1_793_635_200_000_000_000,
            ..Plan::default()
        });
        let mut ids = std::collections::HashSet::new();
        let mut t = 1_793_635_200_000_000_000u64;
        for seq in 1..=50_000u64 {
            // Bursty schedule: many events share a tick, then the clock jumps.
            t = if seq % 97 == 0 { t + 7_000_000 } else { t + 1 };
            let value = generator.event_at(seq, t, t);
            let event = normalized(&value).unwrap();
            assert!(ids.insert(event.envelope().unwrap().event_id.clone()));
            if let NormalizedEvent::Quote(q) = event {
                assert_eq!(q.observed_at.unwrap().nanos as u64, (t % 1_000_000_000));
            }
        }
    }
    #[test]
    fn plateau_requires_every_rule_and_marks_source_saturation_invalid() {
        let mut p = Plateau {
            sent_fraction: 1.,
            durable_fraction: 1.,
            lag_ok: true,
            resource_ok: true,
            exact: true,
            ..Plateau::default()
        };
        assert_eq!(p.verdict(100), "PASS");
        p.backlog_slope = 1.;
        assert_eq!(p.verdict(100), "FAIL");
        p.generator_saturated = true;
        assert_eq!(p.verdict(100), "INVALID");
        assert_eq!(slope(&[(0., 0.), (1., 2.), (2., 4.)]), 2.);
    }
    #[test]
    fn every_plateau_threshold_fails_closed() {
        let pass = Plateau {
            sent_fraction: 1.,
            durable_fraction: 1.,
            lag_ok: true,
            resource_ok: true,
            exact: true,
            ..Plateau::default()
        };
        let failures: [fn(&mut Plateau); 10] = [
            |p| p.sent_fraction = 0.979,
            |p| p.unsent = 1,
            |p| p.lateness_p99_ms = 50.,
            |p| p.durable_fraction = 0.979,
            |p| p.backlog_slope = 1.,
            |p| p.insert_p99_ms = 1000.,
            |p| p.lag_ok = false,
            |p| p.resource_ok = false,
            |p| p.exact = false,
            |p| p.telemetry_gap_seconds = 5.001,
        ];
        for fail in failures {
            let mut sample = pass.clone();
            fail(&mut sample);
            assert_eq!(sample.verdict(100), "FAIL");
        }
        let mut sample = pass;
        sample.backlog_slope = f64::NAN;
        assert_eq!(sample.verdict(100), "FAIL");
    }

    #[test]
    fn named_faults_regenerate_the_exact_wire_payload() {
        for fault in ["F8", "F9"] {
            let plan = Plan {
                fault: fault.into(),
                ..Plan::default()
            };
            let mut generator = Generator::new(plan.clone());
            let mut value = generator.event(plan.rate * 10 + 1);
            let original = normalized(&value)
                .unwrap()
                .envelope()
                .unwrap()
                .event_id
                .clone();
            mutate_wire_event(&plan, &mut value);
            if fault == "F8" {
                assert!(normalized(&value).is_err());
            } else {
                let changed = normalized(&value).unwrap();
                assert_ne!(changed.envelope().unwrap().event_id, original);
                if let NormalizedEvent::Quote(q) = changed {
                    assert!(
                        q.ask_price.parse::<f64>().unwrap() < q.bid_price.parse::<f64>().unwrap()
                    );
                } else {
                    panic!("poison must be a quote");
                }
            }
        }
    }

    #[test]
    fn concurrent_jsonl_records_do_not_interleave() {
        let path = std::env::temp_dir().join(format!("mdload-append-{}", std::process::id()));
        let handles: Vec<_> = (0..4)
            .map(|thread| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for index in 0..1000 {
                        append(
                            &path,
                            &json!({"thread":thread,"index":index,"padding":"x".repeat(256)}),
                        )
                        .unwrap();
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 4000);
        for line in text.lines() {
            serde_json::from_str::<Value>(line).unwrap();
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn ledger_preserves_sent_unsent_and_enforces_cap() {
        let path = std::env::temp_dir().join(format!("mdload-ledger-{}", std::process::id()));
        let mut l = Ledger::create(&path, 3).unwrap();
        l.sent(1, 100).unwrap();
        l.sent(3, 300).unwrap();
        assert_eq!(l.read().unwrap(), vec![100, 0, 300]);
        assert!(l.sent(4, 1).is_err());
        assert!(Ledger::create(&path, EVENT_CAP + 1).is_err());
        std::fs::remove_file(path).unwrap();
    }
}
