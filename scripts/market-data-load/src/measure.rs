use futures::StreamExt;
use mdload::{Generator, Ledger, Plan, Result, append, now_ns, percentiles, save};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time;
use uuid::Uuid;

pub async fn observer(out: PathBuf, base: String) -> Result<()> {
    let client = reqwest::Client::new();
    std::fs::create_dir_all(&out)?;
    let mut tasks = tokio::task::JoinSet::new();
    for symbol in ["AAPL", "BTC/USD"] {
        let out = out.clone();
        let client = client.clone();
        let base = base.clone();
        tasks.spawn(async move {
            let mut last=String::new();
            loop {
                let token=jsonwebtoken::encode(&jsonwebtoken::Header::default(), &json!({"sub":"mdload-observer","iss":"http://mdload.local","aud":"mdload","exp":chrono::Utc::now().timestamp()+86400}),
                    &jsonwebtoken::EncodingKey::from_secret(b"indus-mdload-disposable-secret-32bytes"))?;
                let mut request=client.get(format!("{base}/v1/streams/{}",symbol.replace('/',"%2F"))).bearer_auth(token);
                if !last.is_empty() { request=request.header("Last-Event-ID",&last); }
                append(&out.join("observer.jsonl"),&json!({"at_ns":now_ns(),"kind":"connect","symbol":symbol,"last_event_id":last}))?;
                match request.send().await.and_then(reqwest::Response::error_for_status) {
                    Ok(response) => {
                        let mut stream=response.bytes_stream(); let mut buffer=String::new();
                        let reconnect_at=time::Instant::now()+Duration::from_secs(20);
                        loop {
                            let chunk=tokio::select! { chunk=stream.next()=>chunk, _=time::sleep_until(reconnect_at)=>None };
                            let Some(chunk)=chunk else {break;};
                            let Ok(chunk)=chunk else { break; };
                            buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n","\n"));
                            while let Some(end)=buffer.find("\n\n") {
                                let frame=buffer[..end].to_owned(); buffer.drain(..end+2);
                                let mut kind="comment"; let mut id=""; let mut data=String::new();
                                for line in frame.lines() {
                                    if let Some(v)=line.strip_prefix("event:") { kind=v.trim(); }
                                    if let Some(v)=line.strip_prefix("id:") { id=v.trim(); }
                                    if let Some(v)=line.strip_prefix("data:") { data.push_str(v.trim_start()); }
                                }
                                if !id.is_empty() { last=id.to_owned(); }
                                append(&out.join("observer.jsonl"),&json!({"at_ns":now_ns(),"kind":kind,"id":id,"symbol":symbol,"data":data}))?;
                            }
                            if buffer.len()>1_048_576 { return Err("oversized SSE frame".into()); }
                        }
                    },
                    Err(e)=>append(&out.join("observer.jsonl"),&json!({"at_ns":now_ns(),"kind":"error","symbol":symbol,"error":e.to_string()}))?,
                }
                time::sleep(Duration::from_millis(250)).await;
            }
            #[allow(unreachable_code)]
            Ok::<(),Box<dyn std::error::Error+Send+Sync>>(())
        });
    }
    while let Some(result) = tasks.join_next().await {
        result??;
    }
    Ok(())
}
pub async fn collect(out: PathBuf, base: String, db: String) -> Result<()> {
    std::fs::create_dir_all(&out)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&db)
        .await?;
    let mut tick = time::interval(Duration::from_secs(1));
    let mut count = 0;
    loop {
        tick.tick().await;
        let at = now_ns();
        let mut cursor: Option<f64> = None;
        match client.get(format!("{base}/metrics")).send().await {
            Ok(r) => match r.error_for_status() {
                Ok(r) => {
                    let text = r.text().await?;
                    cursor = metric(&text, "market_journal_cursor");
                    append(&out.join("metrics.jsonl"), &json!({"at_ns":at,"text":text}))?;
                }
                Err(e) => append(
                    &out.join("errors.jsonl"),
                    &json!({"at_ns":at,"stage":"metrics","error":e.to_string()}),
                )?,
            },
            Err(e) => append(
                &out.join("errors.jsonl"),
                &json!({"at_ns":at,"stage":"metrics","error":e.to_string()}),
            )?,
        }
        if count % 5 == 0 {
            let sample=sqlx::query_scalar::<_,Value>(r#"SELECT jsonb_build_object(
                'at_ns', (extract(epoch from clock_timestamp())*1000000000)::bigint,
                'xact_commit', (SELECT xact_commit FROM pg_stat_database WHERE datname=current_database()),
                'wal', (SELECT to_jsonb(w) FROM pg_stat_wal w),
                'connections', (SELECT coalesce(jsonb_object_agg(state,n),'{}') FROM (SELECT coalesce(state,'unknown') state,count(*) n FROM pg_stat_activity GROUP BY 1) a),
                'lock_waits', (SELECT count(*) FROM pg_stat_activity WHERE wait_event_type='Lock'),
                'tables', (SELECT jsonb_object_agg(relname,n_tup_ins) FROM pg_stat_user_tables WHERE schemaname='market_data'),
                'database_bytes',pg_database_size(current_database()),
                'journal_max',(SELECT coalesce(max(sequence),0) FROM market_data.direct_event_journal),
                'journal_lag_rows',(SELECT coalesce(max(sequence),0)-$1::bigint FROM market_data.direct_event_journal),
                'journal_lag_seconds',CASE WHEN $1::bigint IS NULL THEN NULL ELSE (SELECT coalesce(extract(epoch FROM clock_timestamp()-min(recorded_at)),0)::float8 FROM market_data.direct_event_journal WHERE sequence>$1::bigint) END,
                'inserted',(SELECT count(*) FROM market_data.consumed_events))"#).bind(cursor.map(|v|v as i64)).fetch_one(&pool).await;
            match sample {
                Ok(v) => append(&out.join("postgres.jsonl"), &v)?,
                Err(e) => append(
                    &out.join("errors.jsonl"),
                    &json!({"at_ns":now_ns(),"stage":"postgres","error":e.to_string()}),
                )?,
            }
        }
        count += 1;
    }
}
fn read_jsonl(path: &Path) -> Result<Vec<Value>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    std::fs::read_to_string(path)?
        .lines()
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}
pub async fn reconcile(out: &Path, db: &str) -> Result<Value> {
    let plan: Plan = serde_json::from_slice(&std::fs::read(out.join("plan.json"))?)?;
    let times = Ledger::open(&out.join("send-times.bin"))?.read()?;
    let pool = PgPool::connect(db).await?;
    let mut generator = Generator::new(plan.clone());
    let mut expected = Vec::new();
    let mut observer_symbols = HashMap::<String, u64>::new();
    let mut cursor_reconnects = HashMap::<String, u64>::new();
    let mut equity_count = 0u64;
    let mut crypto_count = 0u64;
    let mut malformed_count = 0u64;
    let mut bar_count = 0u64;
    let mut quote_count = 0u64;
    let mut missing = 0u64;
    let mut matched = 0u64;
    let mut mismatches = 0u64;
    let mut insert_ms = Vec::new();
    let mut hold_ms = Vec::new();
    let mut inserts_by_second = HashMap::<u64, u64>::new();
    let mut sends_by_second = HashMap::<u64, u64>::new();
    let mut observed = HashMap::<String, Vec<u64>>::new();
    let mut fanout_ms = Vec::new();
    for frame in read_jsonl(&out.join("observer.jsonl"))? {
        if frame["kind"] == "connect"
            && frame["last_event_id"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
        {
            *cursor_reconnects
                .entry(frame["symbol"].as_str().unwrap_or("unknown").into())
                .or_default() += 1;
        }
        if let (Some(id), Some(at)) = (frame["id"].as_str(), frame["at_ns"].as_u64())
            && !id.is_empty()
        {
            observed.entry(id.into()).or_default().push(at);
            *observer_symbols
                .entry(frame["symbol"].as_str().unwrap_or("unknown").into())
                .or_default() += 1;
        }
    }
    for (index, at) in times.iter().enumerate() {
        let seq = index as u64 + 1;
        let mut value = generator.event(seq);
        mdload::mutate_wire_event(&plan, &mut value);
        if *at != 0 {
            let event = match mdload::normalized(&value) {
                Ok(event) => Some(event),
                Err(_) if plan.fault == "F8" && seq == plan.rate * 10 + 1 => {
                    malformed_count += 1;
                    None
                }
                Err(error) => return Err(error),
            };
            if let Some(event) = event {
                if matches!(event, indus_market_data::event::NormalizedEvent::Bar(_)) {
                    bar_count += 1;
                } else {
                    quote_count += 1;
                }
                if event.symbol().contains('/') {
                    crypto_count += 1;
                } else {
                    equity_count += 1;
                }
                expected.push((seq, *at, event));
            }
        }
        if expected.len() >= 1000 || index + 1 == times.len() {
            let ids: Vec<Uuid> = expected
                .iter()
                .map(|(_, _, e)| Uuid::parse_str(&e.envelope().unwrap().event_id).unwrap())
                .collect();
            let rows=sqlx::query("SELECT c.event_id, (extract(epoch from c.consumed_at)*1000000000)::bigint at_ns, coalesce(to_jsonb(q),to_jsonb(b)) fields FROM market_data.consumed_events c LEFT JOIN market_data.quotes q USING(event_id) LEFT JOIN market_data.bars b USING(event_id) WHERE c.event_id=ANY($1)")
                .bind(&ids).fetch_all(&pool).await?;
            let mut actual = HashMap::<Uuid, (u64, Value)>::new();
            for row in rows {
                let id: Uuid = row.try_get("event_id")?;
                let record = (
                    row.try_get::<i64, _>("at_ns")? as u64,
                    row.try_get("fields")?,
                );
                if actual.insert(id, record).is_some() {
                    mismatches += 1;
                }
            }
            for (seq, at, event) in expected.drain(..) {
                let id = Uuid::parse_str(&event.envelope()?.event_id)?;
                let second = at.saturating_sub(plan.epoch_ns) / 1_000_000_000;
                *sends_by_second.entry(second).or_default() += 1;
                if let Some(received) = observed.remove(&id.to_string()) {
                    for received_at in received {
                        fanout_ms.push((received_at as f64 - at as f64) / 1_000_000.);
                    }
                }
                if let Some((inserted, fields)) = actual.remove(&id) {
                    matched += 1;
                    if fields["event_id"].as_str() != Some(id.to_string().as_str()) {
                        mismatches += 1;
                    }
                    let latency = (inserted as f64 - at as f64) / 1_000_000.;
                    insert_ms.push(latency);
                    if second >= plan.warmup && second < plan.seconds {
                        hold_ms.push(latency);
                    }
                    *inserts_by_second
                        .entry(inserted.saturating_sub(plan.epoch_ns) / 1_000_000_000)
                        .or_default() += 1;
                    if (seq % 100 == 0
                        || matches!(event, indus_market_data::event::NormalizedEvent::Bar(_)))
                        && !fields_match(&event, &fields)
                    {
                        mismatches += 1;
                    }
                } else {
                    missing += 1;
                }
            }
        }
    }
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM market_data.consumed_events")
        .fetch_one(&pool)
        .await?;
    let market_total: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM market_data.quotes)+(SELECT count(*) FROM market_data.bars)",
    )
    .fetch_one(&pool)
    .await?;
    let unexpected = (total as u64).saturating_sub(matched);
    if market_total != total {
        mismatches += market_total.abs_diff(total);
    }
    let timeline:Vec<Value>=(0..=plan.seconds+120).map(|second|json!({"second":second,"sent":sends_by_second.get(&second).copied().unwrap_or(0),"inserted":inserts_by_second.get(&second).copied().unwrap_or(0)})).collect();
    let value = json!({"at_ns":now_ns(),"observer_symbols":observer_symbols,"cursor_reconnects":cursor_reconnects,"equities":equity_count,"crypto":crypto_count,"malformed_sent":malformed_count,"bars":bar_count,"quotes":quote_count,"sent":times.iter().filter(|t|**t!=0).count(),"matched":matched,"missing":missing,"unexpected":unexpected,"field_mismatches":mismatches,"ingest_to_insert_ms":percentiles(insert_ms),"hold_insert_ms":percentiles(hold_ms),"ingest_to_fanout_ms":percentiles(fanout_ms),"timeline":timeline});
    save(&out.join("reconcile.json"), &value)?;
    Ok(value)
}
fn fields_match(event: &indus_market_data::event::NormalizedEvent, row: &Value) -> bool {
    use indus_market_data::event::NormalizedEvent;
    let expected_asset = match event {
        NormalizedEvent::Quote(q) => q.asset_class,
        NormalizedEvent::Bar(b) => b.asset_class,
    };
    let timestamp_matches = |key: &str, seconds: i64, nanos: i32| {
        row[key]
            .as_str()
            .and_then(|s| s.parse::<chrono::DateTime<chrono::Utc>>().ok())
            .is_some_and(|at| {
                at.timestamp_micros() == seconds * 1_000_000 + i64::from(nanos) / 1000
            })
    };
    let stamp = event.envelope().unwrap().occurred_at.as_ref().unwrap();
    if !timestamp_matches("occurred_at", stamp.seconds, stamp.nanos) {
        return false;
    }
    match event {
        NormalizedEvent::Quote(q) => {
            let stamp = q.observed_at.as_ref().unwrap();
            if !timestamp_matches("observed_at", stamp.seconds, stamp.nanos)
                || row["conditions"] != json!(q.conditions)
                || row["tape"] != q.tape
            {
                return false;
            }
        }
        NormalizedEvent::Bar(b) => {
            let start = b.window_start.as_ref().unwrap();
            let end = b.window_end.as_ref().unwrap();
            if !timestamp_matches("window_start", start.seconds, start.nanos)
                || !timestamp_matches("window_end", end.seconds, end.nanos)
                || row["interval_name"] != b.interval
                || row["trade_count"].as_u64() != Some(b.trade_count)
            {
                return false;
            }
        }
    }
    if row["symbol"] != event.symbol()
        || row["asset_class"]
            != if expected_asset == 1 {
                "equity"
            } else {
                "crypto"
            }
    {
        return false;
    }
    let (sequence, numbers): (u64, Vec<(&str, &str)>) = match event {
        NormalizedEvent::Quote(q) => (
            q.provider_sequence,
            vec![
                ("bid_price", &q.bid_price),
                ("ask_price", &q.ask_price),
                ("bid_size", &q.bid_size),
                ("ask_size", &q.ask_size),
            ],
        ),
        NormalizedEvent::Bar(b) => (
            b.provider_sequence,
            vec![
                ("open_price", &b.open),
                ("high_price", &b.high),
                ("low_price", &b.low),
                ("close_price", &b.close),
                ("volume", &b.volume),
                ("volume_weighted_price", &b.volume_weighted_price),
            ],
        ),
    };
    row["provider_sequence"].as_u64() == Some(sequence)
        && numbers
            .into_iter()
            .all(|(key, v)| row[key].as_f64() == v.parse::<f64>().ok())
}
pub fn report(out: &Path) -> Result<()> {
    let plan: Plan = serde_json::from_slice(&std::fs::read(out.join("plan.json"))?)?;
    let r: Value = serde_json::from_slice(&std::fs::read(out.join("reconcile.json"))?)?;
    let frames = read_jsonl(&out.join("frames.jsonl"))?;
    let mut lateness = Vec::new();
    let mut frame_sizes = Vec::new();
    let mut payload_sizes = Vec::new();
    for frame in &frames {
        let at = frame["at_ns"].as_u64().ok_or("frame timestamp absent")?;
        let second = at.saturating_sub(plan.epoch_ns) / 1_000_000_000;
        if second < plan.warmup || second >= plan.seconds {
            continue;
        }
        let count = frame["count"].as_u64().unwrap_or(0);
        frame_sizes.push(count as f64);
        if let Some(bytes) = frame["payload_bytes"].as_u64() {
            payload_sizes.push(bytes as f64);
        }
        for seq in frame["sequences"]
            .as_array()
            .ok_or("frame sequences absent")?
        {
            let due =
                plan.epoch_ns + seq.as_u64().ok_or("invalid sequence")? * 1_000_000_000 / plan.rate;
            lateness.push((at as f64 - due as f64) / 1_000_000.);
        }
    }
    let late = percentiles(lateness);
    save(
        &out.join("source-summary.json"),
        &json!({"lateness_ms":late,"frame_events":percentiles(frame_sizes),"frame_bytes":percentiles(payload_sizes)}),
    )?;
    let mut points = Vec::new();
    let mut sent = 0u64;
    let mut inserted = 0u64;
    let mut hold_sent = 0u64;
    let mut hold_inserted = 0u64;
    for v in r["timeline"].as_array().ok_or("missing timeline")? {
        let sec = v["second"].as_u64().unwrap();
        let s = v["sent"].as_u64().unwrap();
        let i = v["inserted"].as_u64().unwrap();
        sent += s;
        inserted += i;
        if sec >= plan.warmup && sec < plan.seconds {
            hold_sent += s;
            hold_inserted += i;
        }
        if sec >= plan.warmup + (plan.seconds - plan.warmup) / 2 && sec < plan.seconds {
            points.push((sec as f64, sent as f64 - inserted as f64));
        }
    }
    let hold = (plan.seconds - plan.warmup) as f64;
    let evidence = resource_evidence(out, &plan)?;
    save(&out.join("evidence.json"), &evidence)?;
    let mut p = mdload::Plateau {
        sent_fraction: hold_sent as f64 / (hold * plan.rate as f64),
        unsent: (plan.rate * plan.seconds).saturating_sub(r["sent"].as_u64().unwrap_or(0)),
        lateness_p99_ms: late.p99,
        durable_fraction: if hold_sent > 0 {
            hold_inserted as f64 / hold_sent as f64
        } else {
            0.
        },
        backlog_slope: mdload::slope(&points),
        insert_p99_ms: r["hold_insert_ms"]["p99"].as_f64().unwrap_or(f64::INFINITY),
        lag_ok: evidence["lag_ok"] == true,
        resource_ok: evidence["resource_ok"] == true,
        exact: r["missing"] == 0 && r["unexpected"] == 0 && r["field_mismatches"] == 0,
        telemetry_gap_seconds: evidence["telemetry_gap_seconds"].as_f64().unwrap_or(1e9),
        generator_saturated: evidence["generator_saturated"] == true,
    };
    if late.p99 >= 50.
        && evidence["target_cpu_percent_max"]
            .as_f64()
            .is_some_and(|cpu| cpu < 20.)
        && evidence["ingest_queue_depth_max_sampled"]
            .as_f64()
            .is_none_or(|depth| depth < 1.)
        && p.durable_fraction >= 0.98
    {
        p.generator_saturated = true;
    }
    let stopped: Value = std::fs::read(out.join("source-stop.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(json!({}));
    let truncated = stopped["scheduled"]
        .as_u64()
        .is_some_and(|n| n < plan.rate * plan.seconds)
        && !out.join("abort.txt").exists()
        && plan.fault.is_empty();
    let expected_stall = plan.fault == "F9"
        && std::fs::read_to_string(out.join("abort.txt"))
            .is_ok_and(|s| s.trim() == "expected_poison_stall");
    let verdict = if expected_stall {
        "EXPECTED_STALL"
    } else if truncated {
        "INVALID"
    } else {
        p.verdict(plan.rate)
    };
    save(
        &out.join("plateau.json"),
        &json!({"verdict":verdict,"rules":p,"unexpectedly_truncated_schedule":truncated}),
    )?;
    let text = format!(
        "# Local market-data run\n\nLaptop, shared. Rate: {} events/s; {} s; warm-up {} s; {} symbols; distribution {}; bars {}; frame max {}.\n\nVerdict: **{}**. Missing resource or lag evidence fails closed.\n\n| Metric | Result |\n| --- | --- |\n| Sent / scheduled | {} / {} |\n| Durable matches | {} |\n| Missing / unexpected / field mismatches | {} / {} / {} |\n| Hold durable fraction | {:.4} |\n| Backlog slope (events/s) | {:.3} |\n| Source lateness p99 (ms) | {:.3} |\n\nLatency distributions (ms; p50 / p95 / p99 / max and count):\n\n```json\n{}\n```\n\nFull per-second durable backlog inputs are in `reconcile.json`; resource and lag evidence in `evidence.json`. Kafka acceptance, PostgreSQL insert and SSE delivery are separate measurements.\n",
        plan.rate,
        plan.seconds,
        plan.warmup,
        plan.symbols,
        if plan.hot { "hot" } else { "uniform" },
        if plan.historical {
            "historical"
        } else {
            "realistic"
        },
        plan.frame_max,
        verdict,
        r["sent"],
        plan.rate * plan.seconds,
        r["matched"],
        r["missing"],
        r["unexpected"],
        r["field_mismatches"],
        p.durable_fraction,
        p.backlog_slope,
        late.p99,
        serde_json::to_string_pretty(
            &json!({"insert":r["ingest_to_insert_ms"],"fanout":r["ingest_to_fanout_ms"]})
        )?
    );
    std::fs::write(out.join("report.md"), text)?;
    println!("{verdict}");
    Ok(())
}

fn metric(text: &str, name: &str) -> Option<f64> {
    text.lines().find_map(|line| {
        line.strip_prefix(&format!("{name} "))
            .and_then(|n| n.parse().ok())
    })
}
fn resource_evidence(out: &Path, plan: &Plan) -> Result<Value> {
    let config: Value = std::fs::read(out.join("compose-resolved.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(json!({}));
    let vm: Value = serde_json::from_slice(&std::fs::read(out.join("docker-info.json"))?)?;
    let cpu_value = &config["services"]["source"]["cpus"];
    let source_cpus = cpu_value
        .as_f64()
        .or_else(|| cpu_value.as_str().and_then(|s| s.parse().ok()))
        .filter(|n| *n > 0.)
        .unwrap_or(vm["NCPU"].as_f64().unwrap_or(1.));
    let mut memory_max = 0f64;
    let mut source_cpu_max = 0f64;
    let mut target_cpu_max = 0f64;
    let mut stats_times = Vec::new();
    let mut metric_times = Vec::new();
    let mut stats_count = 0;
    let mut restarts = false;
    for entry in std::fs::read_dir(out)? {
        let path = entry?.path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("stats-") && name.ends_with(".jsonl") {
            if let Ok(at) = chrono::NaiveDateTime::parse_from_str(
                name.trim_start_matches("stats-").trim_end_matches(".jsonl"),
                "%Y%m%dT%H%M%SZ",
            ) {
                stats_times.push(at.and_utc().timestamp() as f64);
            }
            for sample in read_jsonl(&path)? {
                let name = sample["Name"].as_str().unwrap_or("");
                let pct = |key: &str| {
                    sample[key]
                        .as_str()
                        .unwrap_or("")
                        .trim_end_matches('%')
                        .parse::<f64>()
                        .unwrap_or(f64::NAN)
                };
                if name.contains("market-data") {
                    memory_max = memory_max.max(pct("MemPerc"));
                    target_cpu_max = target_cpu_max.max(pct("CPUPerc"));
                    stats_count += 1;
                }
                if name.contains("source") {
                    source_cpu_max = source_cpu_max.max(pct("CPUPerc"));
                }
            }
        }
        if name.starts_with("state-") {
            for state in read_jsonl(&path)? {
                if state["RestartCount"].as_u64().unwrap_or(1) > 0
                    || state["State"]["OOMKilled"] != false
                    || state["State"]["Running"] != true
                {
                    restarts = true;
                }
            }
        }
    }
    let metrics = read_jsonl(&out.join("metrics.jsonl"))?;
    let mut max_gap = if metrics.len() < 2 { 1e9 } else { 0f64 };
    let mut previous = None;
    let mut queue_max = 0f64;
    let mut publish_hist = Value::Null;
    let mut consume_hist = Value::Null;
    let mut publish_sum = 0f64;
    let mut publish_count = 0f64;
    for sample in &metrics {
        if let Some(at) = sample["at_ns"].as_u64() {
            if let Some(prev) = previous {
                max_gap = max_gap.max((at - prev) as f64 / 1e9);
            }
            previous = Some(at);
            metric_times.push(at as f64 / 1e9);
        }
        if let Some(text) = sample["text"].as_str() {
            queue_max = queue_max.max(metric(text, "market_ingest_queue_depth").unwrap_or(0.));
            publish_hist = histogram_summary(text, "market_publish_duration_seconds");
            consume_hist = histogram_summary(text, "market_consume_persist_duration_seconds");
            publish_sum =
                metric(text, "market_publish_duration_seconds_sum").unwrap_or(publish_sum);
            publish_count =
                metric(text, "market_publish_duration_seconds_count").unwrap_or(publish_count);
        }
    }
    let start = plan.epoch_ns as f64 / 1e9 + plan.warmup as f64;
    let end = plan.epoch_ns as f64 / 1e9 + plan.seconds as f64;
    let coverage_gap = |mut samples: Vec<f64>| {
        samples.retain(|at| *at >= start && *at <= end);
        samples.extend([start, end]);
        samples.sort_by(f64::total_cmp);
        samples.windows(2).map(|v| v[1] - v[0]).fold(0f64, f64::max)
    };
    let resource_gap = coverage_gap(stats_times);
    max_gap = max_gap.max(coverage_gap(metric_times)).max(resource_gap);
    let db = read_jsonl(&out.join("postgres.jsonl"))?;
    let lag: Vec<f64> = db
        .iter()
        .filter(|v| {
            v["at_ns"].as_u64().is_some_and(|at| {
                at >= plan.epoch_ns + plan.warmup * 1_000_000_000
                    && at < plan.epoch_ns + plan.seconds * 1_000_000_000
            })
        })
        .filter_map(|v| v["journal_lag_seconds"].as_f64())
        .collect();
    let direct = !std::fs::read_to_string(out.join("compose-resolved.yaml"))
        .unwrap_or_default()
        .contains("EVENT_TRANSPORT: kafka");
    let lag_p = percentiles(lag);
    let mut lag_points = Vec::new();
    for entry in std::fs::read_dir(out)? {
        let path = entry?.path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("kafka-lag-") {
            let content = std::fs::read_to_string(path)?;
            let lag = content.lines().find_map(|line| {
                line.strip_prefix("TOTAL-LAG")
                    .and_then(|n| n.trim().parse::<f64>().ok())
            });
            let at = name
                .trim_start_matches("kafka-lag-")
                .trim_end_matches(".txt")
                .parse::<u64>()
                .ok();
            if let (Some(lag), Some(at)) = (lag, at)
                && at
                    >= plan.epoch_ns / 1_000_000_000
                        + plan.warmup
                        + (plan.seconds - plan.warmup) / 2
                && at < plan.epoch_ns / 1_000_000_000 + plan.seconds
            {
                lag_points.push((at as f64, lag));
            }
        }
    }
    let kafka_slope = mdload::slope(&lag_points);
    let baseline = out.join("baseline-db-only").exists();
    let lag_ok = if baseline {
        true
    } else if direct {
        lag_p.count > 0 && lag_p.p99 < 2.
    } else {
        kafka_slope < plan.rate as f64 * 0.01
    };
    Ok(
        json!({"resource_ok":stats_count>0 && !restarts && memory_max<80.,"memory_percent_max":memory_max,"source_cpu_percent_max":source_cpu_max,"target_cpu_percent_max":target_cpu_max,
        "generator_saturated":source_cpu_max/source_cpus>85.,"source_allocated_cpus":source_cpus,"source_cpu_percent_normalized_max":source_cpu_max/source_cpus,"telemetry_gap_seconds":max_gap,"resource_gap_seconds":resource_gap,"lag_ok":lag_ok,"journal_lag_seconds":lag_p,"kafka_lag_slope":kafka_slope,
        "publish_duration_seconds_sum":publish_sum,"publish_attempts":publish_count,"publish_histogram":publish_hist,"consume_persist_histogram":consume_hist,"ingest_queue_depth_max_sampled":queue_max}),
    )
}

pub async fn clock(out: &Path, db: &str) -> Result<()> {
    let before = now_ns();
    let probe: Value = reqwest::get("http://source:8090/status")
        .await?
        .error_for_status()?
        .json()
        .await?;
    let received = now_ns();
    let source = probe["at_ns"]
        .as_u64()
        .ok_or("source probe timestamp absent")?;
    let pool = PgPool::connect(db).await?;
    let database:i64=sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp())*1000000000)::bigint FROM (SELECT $1::bigint source_probe_ns) probe")
        .bind(source as i64).fetch_one(&pool).await?;
    save(
        &out.join("clock.json"),
        &json!({"source_probe_ns":source,"observer_before_ns":before,"observer_received_ns":received,"database_read_ns":database,"observer_after_ns":now_ns(),"interpretation":"same Docker kernel clock; offsets include network and scheduling delay, bounded by the recorded request windows"}),
    )?;
    Ok(())
}

pub async fn slow_observer(out: &Path, base: &str) -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let url = reqwest::Url::parse(base)?;
    if url.scheme() != "http" {
        return Err("slow observer is local HTTP only".into());
    }
    let mut socket = tokio::net::TcpStream::connect((
        url.host_str().ok_or("target host absent")?,
        url.port().unwrap_or(80),
    ))
    .await?;
    socket2::SockRef::from(&socket).set_recv_buffer_size(1024)?;
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &json!({"sub":"mdload-slow-observer","iss":"http://mdload.local","aud":"mdload","exp":chrono::Utc::now().timestamp()+600}),
        &jsonwebtoken::EncodingKey::from_secret(b"indus-mdload-disposable-secret-32bytes"),
    )?;
    socket.write_all(format!("GET /v1/streams/AAPL HTTP/1.1\r\nHost: market-data\r\nAuthorization: Bearer {token}\r\n\r\n").as_bytes()).await?;
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") && header.len() < 16384 {
        header.push(socket.read_u8().await?);
    }
    if !String::from_utf8_lossy(&header).contains("200 OK") {
        return Err("slow observer authentication failed".into());
    }
    save(
        &out.join("slow-observer-start.json"),
        &json!({"at_ns":now_ns(),"pause_seconds":30,"receive_buffer_bytes":1024}),
    )?;
    time::sleep(Duration::from_secs(30)).await;
    let deadline = time::Instant::now() + Duration::from_secs(60);
    let mut data = Vec::new();
    let mut buffer = [0; 16384];
    while time::Instant::now() < deadline {
        let count = match time::timeout_at(deadline, socket.read(&mut buffer)).await {
            Ok(result) => result?,
            Err(_) => break,
        };
        if count == 0 {
            break;
        }
        data.extend_from_slice(&buffer[..count]);
        if String::from_utf8_lossy(&data).contains("slow_consumer") {
            save(
                &out.join("slow-observer.json"),
                &json!({"at_ns":now_ns(),"slow_consumer_gap":true,"received_bytes":data.len()}),
            )?;
            return Ok(());
        }
        if data.len() > 16 * 1024 * 1024 {
            return Err("slow observer capture cap exceeded".into());
        }
    }
    save(
        &out.join("slow-observer.json"),
        &json!({"at_ns":now_ns(),"slow_consumer_gap":false,"received_bytes":data.len()}),
    )?;
    Err("no slow-consumer gap observed within the challenge window".into())
}

fn histogram_summary(text: &str, name: &str) -> Value {
    let count = metric(text, &format!("{name}_count")).unwrap_or(0.);
    let mut buckets = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(&format!("{name}_bucket{{le=\""))
            && let Some((bound, n)) = rest.split_once("\"} ")
            && let (Ok(bound), Ok(n)) = (bound.parse::<f64>(), n.parse::<f64>())
        {
            buckets.push((bound, n));
        }
    }
    buckets.sort_by(|a, b| a.0.total_cmp(&b.0));
    let bound = |fraction: f64| {
        buckets
            .iter()
            .find(|(_, n)| count > 0. && *n >= count * fraction)
            .and_then(|(b, _)| if b.is_finite() { Some(*b) } else { None })
    };
    json!({"count":count,"p50_upper_seconds":bound(0.5),"p95_upper_seconds":bound(0.95),"p99_upper_seconds":bound(0.99),"max_upper_seconds":bound(1.),"note":"histogram bucket upper bounds; null means no samples or unbounded"})
}
