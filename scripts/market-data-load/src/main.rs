mod measure;
mod source;
mod speedtest;
use mdload::Result;
use std::path::PathBuf;
#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_default();
    let out = PathBuf::from(std::env::var("MDLOAD_OUT").unwrap_or_else(|_| "/runs/current".into()));
    let base = std::env::var("MDLOAD_TARGET").unwrap_or_else(|_| "http://market-data:8081".into());
    match command.as_str() {
        "source"=>source::run(out).await?,
        "slow-observer"=>measure::slow_observer(&out,&base).await?,
        "observer"=>measure::observer(out,base).await?,
        "clock"=>measure::clock(&out,&std::env::var("DATABASE_URL")?).await?,
        "collect"=>measure::collect(out,base,std::env::var("DATABASE_URL")?).await?,
        "reconcile"=> { measure::reconcile(&out,&std::env::var("DATABASE_URL")?).await?; },
        "report"=>measure::report(&out)?,
        "speedtest"=>speedtest::run().await?,
        "sink"=>speedtest::sink().await?,
        "symbols"=>println!("{}",mdload::Plan::default().symbols().join(",")),
        _=>return Err("usage: mdload source|observer|collect|reconcile|report|speedtest|sink|symbols; configure through MDLOAD_OUT, MDLOAD_TARGET, DATABASE_URL; POST a Plan to source /stage".into()),
    }
    Ok(())
}
