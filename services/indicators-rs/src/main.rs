use axum::{extract::State, routing::{get, post}, Json, Router};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, sync::Arc, time::Instant};
use tokio::net::TcpListener;

// ─── Types ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize)]
pub struct Candle {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

#[derive(Debug, Deserialize)]
pub struct FactorizeReq {
    pub candles: Vec<Candle>,
    pub symbol: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FactorizeResp {
    pub symbol: String,
    pub rsi: f64,
    pub macd_line: f64,
    pub macd_signal: f64,
    pub macd_hist: f64,
    pub atr: f64,
    pub atr_pct: f64,
    pub bb_upper: f64,
    pub bb_mid: f64,
    pub bb_lower: f64,
    pub bb_squeeze: bool,
    pub ma7: f64,
    pub ma25: f64,
    pub ma99: f64,
    pub ma_convergence: bool,
    pub vsa_anomaly: bool,
    pub vsa_score: f64,
    pub confluence_score: u8,
    pub grade: String,
    pub direction: String,
    pub latency_us: u64,
}

#[derive(Debug, Deserialize)]
pub struct BacktestReq {
    pub candles: Vec<Candle>,
    pub strategy: String, // "ema_cross" | "rsi_reversion" | "bb_squeeze"
    pub initial_capital: Option<f64>,
    pub fee_pct: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct BacktestResp {
    pub strategy: String,
    pub total_trades: usize,
    pub win_rate: f64,
    pub total_pnl_pct: f64,
    pub sharpe: f64,
    pub sortino: f64,
    pub max_drawdown_pct: f64,
    pub profit_factor: f64,
    pub equity_curve: Vec<f64>,
    pub latency_us: u64,
}

#[derive(Debug, Deserialize)]
pub struct VsaReq {
    pub candles: Vec<Candle>,
}

#[derive(Debug, Serialize)]
pub struct VsaResp {
    pub anomaly: bool,
    pub score: f64,
    pub signal: String, // "accumulation" | "distribution" | "neutral"
}

#[derive(Debug, Deserialize)]
pub struct SqueezeReq {
    pub candles: Vec<Candle>,
}

#[derive(Debug, Serialize)]
pub struct SqueezeResp {
    pub squeeze_active: bool,
    pub ma7: f64,
    pub ma25: f64,
    pub ma99: f64,
    pub convergence_pct: f64,
}

#[derive(Debug, Serialize)]
pub struct HealthResp {
    pub ok: bool,
    pub version: &'static str,
    pub uptime_s: u64,
}

// ─── Indicators ───────────────────────────────────────────────────────────────

fn ema(values: &[f64], period: usize) -> Vec<f64> {
    if values.len() < period { return vec![]; }
    let k = 2.0 / (period as f64 + 1.0);
    let mut result = Vec::with_capacity(values.len());
    let mut prev = values[..period].iter().sum::<f64>() / period as f64;
    result.push(prev);
    for v in &values[period..] {
        prev = v * k + prev * (1.0 - k);
        result.push(prev);
    }
    result
}

fn sma(values: &[f64], period: usize) -> f64 {
    if values.len() < period { return 0.0; }
    values[values.len() - period..].iter().sum::<f64>() / period as f64
}

fn rsi(closes: &[f64], period: usize) -> f64 {
    if closes.len() < period + 1 { return 50.0; }
    let tail = &closes[closes.len() - (period + 1)..];
    let (mut avg_gain, mut avg_loss) = (0.0_f64, 0.0_f64);
    for i in 1..tail.len() {
        let diff = tail[i] - tail[i - 1];
        if diff > 0.0 { avg_gain += diff; } else { avg_loss += diff.abs(); }
    }
    avg_gain /= period as f64;
    avg_loss /= period as f64;
    if avg_loss == 0.0 { return 100.0; }
    100.0 - 100.0 / (1.0 + avg_gain / avg_loss)
}

fn macd(closes: &[f64]) -> (f64, f64, f64) {
    let fast = ema(closes, 12);
    let slow = ema(closes, 26);
    if fast.is_empty() || slow.is_empty() { return (0.0, 0.0, 0.0); }
    let off = fast.len().min(slow.len());
    let diff: Vec<f64> = fast[fast.len() - off..].iter()
        .zip(slow[slow.len() - off..].iter())
        .map(|(f, s)| f - s)
        .collect();
    let sig = ema(&diff, 9);
    let line = *diff.last().unwrap_or(&0.0);
    let signal = *sig.last().unwrap_or(&0.0);
    (line, signal, line - signal)
}

fn atr(candles: &[Candle], period: usize) -> f64 {
    if candles.len() < 2 { return 0.0; }
    let trs: Vec<f64> = candles.windows(2).map(|w| {
        let prev_close = w[0].close;
        let hl = w[1].high - w[1].low;
        let hc = (w[1].high - prev_close).abs();
        let lc = (w[1].low  - prev_close).abs();
        hl.max(hc).max(lc)
    }).collect();
    trs[trs.len().saturating_sub(period)..].iter().sum::<f64>()
        / trs.len().min(period) as f64
}

fn bollinger(closes: &[f64], period: usize, mult: f64) -> (f64, f64, f64) {
    if closes.len() < period { return (0.0, 0.0, 0.0); }
    let tail = &closes[closes.len() - period..];
    let mid = tail.iter().sum::<f64>() / period as f64;
    let var_ = tail.iter().map(|x| (x - mid).powi(2)).sum::<f64>() / period as f64;
    let std_dev = var_.sqrt();
    (mid + mult * std_dev, mid, mid - mult * std_dev)
}

fn vsa_score(candles: &[Candle]) -> (f64, bool) {
    if candles.len() < 20 { return (0.0, false); }
    let tail = &candles[candles.len() - 20..];
    let avg_vol: f64 = tail.iter().map(|c| c.volume).sum::<f64>() / 20.0;
    let last = tail.last().unwrap();
    let spread = last.high - last.low;
    let avg_spread: f64 = tail.iter().map(|c| c.high - c.low).sum::<f64>() / 20.0;

    let vol_ratio  = last.volume / avg_vol.max(1.0);
    let spread_ratio = spread / avg_spread.max(0.0001);
    let close_pos  = if spread > 0.0 { (last.close - last.low) / spread } else { 0.5 };
    let bull = last.close > last.open;

    // Accumulation: high volume + narrow spread + closes upper half
    let accum = if vol_ratio > 1.5 && spread_ratio < 0.8 && close_pos > 0.6 { 0.8 } else { 0.0 };
    // Distribution: high volume + wide spread + closes lower half
    let distr = if vol_ratio > 1.5 && spread_ratio > 1.2 && close_pos < 0.4 { 0.7 } else { 0.0 };
    // Climax buy: ultra high vol + long wick + bull
    let climax = if vol_ratio > 2.5 && bull && close_pos > 0.7 { 1.0 } else { 0.0 };

    let score = (accum + climax - distr).clamp(0.0, 1.0);
    (score, score > 0.6)
}

fn ma_convergence(closes: &[f64]) -> (f64, f64, f64, bool) {
    let ma7  = sma(closes, 7);
    let ma25 = sma(closes, 25);
    let ma99 = sma(closes, 99);
    // Convergence when all 3 within 2% of each other
    let range = [ma7, ma25, ma99].iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        - [ma7, ma25, ma99].iter().cloned().fold(f64::INFINITY, f64::min);
    let pct = if ma25 > 0.0 { range / ma25 * 100.0 } else { 0.0 };
    (ma7, ma25, ma99, pct < 2.0)
}

// ─── Backtest engine ──────────────────────────────────────────────────────────

fn run_backtest(candles: &[Candle], strategy: &str, capital: f64, fee_pct: f64) -> BacktestResp {
    let t0 = Instant::now();
    let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
    let mut equity = capital;
    let mut peak   = capital;
    let mut max_dd = 0.0_f64;
    let mut wins   = 0usize;
    let mut losses = 0usize;
    let mut gross_profit = 0.0_f64;
    let mut gross_loss   = 0.0_f64;
    let mut equity_curve = vec![capital];
    let mut in_trade = false;
    let mut entry_price = 0.0_f64;
    let mut trade_dir = 0i8; // 1 = long, -1 = short

    let n = closes.len();
    for i in 100..n {
        let slice = &candles[..i];
        let c_sl  = &closes[..i];

        let signal: i8 = match strategy {
            "ema_cross" => {
                let fast = ema(c_sl, 12);
                let slow = ema(c_sl, 26);
                if fast.len() < 2 || slow.len() < 2 { 0 }
                else {
                    let (pf, ps) = (fast[fast.len()-2], slow[slow.len()-2]);
                    let (cf, cs) = (fast[fast.len()-1], slow[slow.len()-1]);
                    if cf > cs && pf <= ps { 1 }
                    else if cf < cs && pf >= ps { -1 }
                    else { 0 }
                }
            },
            "rsi_reversion" => {
                let r = rsi(c_sl, 14);
                if r < 30.0 { 1 } else if r > 70.0 { -1 } else { 0 }
            },
            "bb_squeeze" => {
                let (bb_up, bb_mid, bb_lo) = bollinger(c_sl, 20, 2.0);
                let last_close = closes[i - 1];
                if last_close > bb_up { -1 }
                else if last_close < bb_lo { 1 }
                else { 0 }
            },
            _ => 0,
        };

        if !in_trade && signal != 0 {
            in_trade     = true;
            entry_price  = closes[i];
            trade_dir    = signal;
        } else if in_trade && signal != 0 && signal != trade_dir {
            let ret = trade_dir as f64 * (closes[i] - entry_price) / entry_price;
            let pnl = equity * ret * (1.0 - fee_pct * 2.0 / 100.0);
            equity += pnl;
            equity_curve.push(equity);
            if pnl > 0.0 { wins += 1; gross_profit += pnl; }
            else          { losses += 1; gross_loss   += pnl.abs(); }
            peak   = peak.max(equity);
            max_dd = max_dd.max((peak - equity) / peak);
            entry_price = closes[i];
            trade_dir   = signal;
        }
    }

    let total_trades = wins + losses;
    let win_rate = if total_trades > 0 { wins as f64 / total_trades as f64 } else { 0.0 };
    let total_pnl_pct = (equity - capital) / capital * 100.0;
    let profit_factor = if gross_loss > 0.0 { gross_profit / gross_loss } else { gross_profit };

    // Simplified Sharpe from equity curve returns
    let rets: Vec<f64> = equity_curve.windows(2).map(|(w)| (w[1] - w[0]) / w[0]).collect();
    let mean_r = if rets.is_empty() { 0.0 } else { rets.iter().sum::<f64>() / rets.len() as f64 };
    let std_r  = if rets.len() < 2 { 1.0 } else {
        (rets.iter().map(|r| (r - mean_r).powi(2)).sum::<f64>() / rets.len() as f64).sqrt().max(0.0001)
    };
    let downside: Vec<f64> = rets.iter().filter(|&&r| r < 0.0).map(|r| r.powi(2)).collect();
    let down_std = if downside.is_empty() { 0.0001 } else {
        (downside.iter().sum::<f64>() / downside.len() as f64).sqrt().max(0.0001)
    };
    let sharpe  = mean_r / std_r * (252_f64).sqrt();
    let sortino = mean_r / down_std * (252_f64).sqrt();

    BacktestResp {
        strategy: strategy.to_string(),
        total_trades,
        win_rate,
        total_pnl_pct,
        sharpe,
        sortino,
        max_drawdown_pct: max_dd * 100.0,
        profit_factor,
        equity_curve,
        latency_us: t0.elapsed().as_micros() as u64,
    }
}

// ─── Handlers ─────────────────────────────────────────────────────────────────

async fn factorize(Json(req): Json<FactorizeReq>) -> Json<FactorizeResp> {
    let t0 = Instant::now();
    let candles = &req.candles;
    if candles.len() < 26 {
        return Json(FactorizeResp {
            symbol: req.symbol.unwrap_or_default(),
            rsi: 50.0, macd_line: 0.0, macd_signal: 0.0, macd_hist: 0.0,
            atr: 0.0, atr_pct: 0.0, bb_upper: 0.0, bb_mid: 0.0, bb_lower: 0.0,
            bb_squeeze: false, ma7: 0.0, ma25: 0.0, ma99: 0.0, ma_convergence: false,
            vsa_anomaly: false, vsa_score: 0.0, confluence_score: 0, grade: "F".into(),
            direction: "NEUTRAL".into(), latency_us: t0.elapsed().as_micros() as u64,
        });
    }

    let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
    let rsi_v  = rsi(&closes, 14);
    let (ml, ms, mh) = macd(&closes);
    let atr_v  = atr(candles, 14);
    let atr_pct = if closes[closes.len()-1] > 0.0 { atr_v / closes[closes.len()-1] * 100.0 } else { 0.0 };
    let (bb_up, bb_mid, bb_lo) = bollinger(&closes, 20, 2.0);
    let bb_bw  = if bb_mid > 0.0 { (bb_up - bb_lo) / bb_mid } else { 0.0 };
    let (ma7, ma25, ma99, conv) = ma_convergence(&closes);
    let (vsa_sc, vsa_an) = vsa_score(candles);

    // Confluence scoring
    let mut conf = 0u8;
    if rsi_v < 40.0 || rsi_v > 60.0 { conf += 1; }
    if mh.abs() > 0.0001 { conf += 1; }
    if bb_bw < 0.05 { conf += 1; } // squeeze
    if conv { conf += 1; }
    if vsa_an { conf += 1; }

    let grade = match conf {
        5   => "A",
        4   => "A",
        3   => "B",
        2   => "C",
        _   => "D",
    };

    let last_close = *closes.last().unwrap();
    let direction = if rsi_v > 55.0 && ml > ms && last_close > ma25 { "LONG" }
        else if rsi_v < 45.0 && ml < ms && last_close < ma25 { "SHORT" }
        else { "NEUTRAL" };

    Json(FactorizeResp {
        symbol: req.symbol.unwrap_or_else(|| "UNKNOWN".into()),
        rsi: rsi_v, macd_line: ml, macd_signal: ms, macd_hist: mh,
        atr: atr_v, atr_pct, bb_upper: bb_up, bb_mid, bb_lower: bb_lo,
        bb_squeeze: bb_bw < 0.05, ma7, ma25, ma99, ma_convergence: conv,
        vsa_anomaly: vsa_an, vsa_score: vsa_sc, confluence_score: conf,
        grade: grade.into(), direction: direction.into(),
        latency_us: t0.elapsed().as_micros() as u64,
    })
}

async fn backtest(Json(req): Json<BacktestReq>) -> Json<BacktestResp> {
    let capital  = req.initial_capital.unwrap_or(10_000.0);
    let fee_pct  = req.fee_pct.unwrap_or(0.04);
    Json(run_backtest(&req.candles, &req.strategy, capital, fee_pct))
}

async fn vsa(Json(req): Json<VsaReq>) -> Json<VsaResp> {
    let (score, anomaly) = vsa_score(&req.candles);
    let signal = if score > 0.6 { "accumulation" } else if score < 0.3 { "distribution" } else { "neutral" };
    Json(VsaResp { anomaly, score, signal: signal.into() })
}

async fn squeeze(Json(req): Json<SqueezeReq>) -> Json<SqueezeResp> {
    let closes: Vec<f64> = req.candles.iter().map(|c| c.close).collect();
    let (ma7, ma25, ma99, active) = ma_convergence(&closes);
    let range = [ma7, ma25, ma99].iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        - [ma7, ma25, ma99].iter().cloned().fold(f64::INFINITY, f64::min);
    let pct = if ma25 > 0.0 { range / ma25 * 100.0 } else { 0.0 };
    Json(SqueezeResp { squeeze_active: active, ma7, ma25, ma99, convergence_pct: pct })
}

static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

async fn health() -> Json<HealthResp> {
    let uptime = START.get().map(|t| t.elapsed().as_secs()).unwrap_or(0);
    Json(HealthResp { ok: true, version: env!("CARGO_PKG_VERSION"), uptime_s: uptime })
}

// ─── Main ─────────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    START.get_or_init(Instant::now);
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8090);

    let app = Router::new()
        .route("/health",     get(health))
        .route("/factorize",  post(factorize))
        .route("/backtest",   post(backtest))
        .route("/vsa",        post(vsa))
        .route("/squeeze",    post(squeeze));

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    println!("indicators-rs listening on :{port}");
    let listener = TcpListener::bind(addr).await.expect("bind failed");
    axum::serve(listener, app).await.expect("server failed");
}
