//! Port of `IndicatorUtils`. Every accumulation keeps Java's operation order, because
//! the results must match bit for bit.

fn blank(length: usize) -> Vec<f64> {
    vec![f64::NAN; length]
}

pub fn ema(values: &[f64], period: usize) -> Vec<f64> {
    let mut output = blank(values.len());
    if period == 0 || values.len() < period {
        return output;
    }
    let mut sum = 0.0;
    for value in &values[..period] {
        sum += value;
    }
    let mut previous = sum / period as f64;
    output[period - 1] = previous;
    let multiplier = 2.0 / (period as f64 + 1.0);
    for i in period..values.len() {
        previous = (values[i] - previous) * multiplier + previous;
        output[i] = previous;
    }
    output
}

pub fn sma(values: &[f64], period: usize) -> Vec<f64> {
    let mut output = blank(values.len());
    if period == 0 || values.len() < period {
        return output;
    }
    let mut sum = 0.0;
    for i in 0..values.len() {
        sum += values[i];
        if i >= period {
            sum -= values[i - period];
        }
        if i >= period - 1 {
            output[i] = sum / period as f64;
        }
    }
    output
}

/// Population standard deviation, recomputed for every window.
pub fn stddev(values: &[f64], period: usize) -> Vec<f64> {
    let mut output = blank(values.len());
    if period == 0 || values.len() < period {
        return output;
    }
    for i in period - 1..values.len() {
        let window = &values[i + 1 - period..=i];
        let mut mean = 0.0;
        for value in window {
            mean += value;
        }
        mean /= period as f64;
        let mut variance = 0.0;
        for value in window {
            let distance = value - mean;
            variance += distance * distance;
        }
        output[i] = (variance / period as f64).sqrt();
    }
    output
}

pub struct Bollinger {
    pub middle: Vec<f64>,
    pub upper: Vec<f64>,
    pub lower: Vec<f64>,
}

pub fn bollinger(values: &[f64], period: usize, multiplier: f64) -> Bollinger {
    let middle = sma(values, period);
    let deviation = stddev(values, period);
    let mut upper = blank(values.len());
    let mut lower = blank(values.len());
    for i in 0..values.len() {
        if !middle[i].is_nan() && !deviation[i].is_nan() {
            upper[i] = middle[i] + multiplier * deviation[i];
            lower[i] = middle[i] - multiplier * deviation[i];
        }
    }
    Bollinger {
        middle,
        upper,
        lower,
    }
}

pub fn macd_line(values: &[f64], fast: usize, slow: usize) -> Vec<f64> {
    let fast = ema(values, fast);
    let slow = ema(values, slow);
    let mut output = blank(values.len());
    for i in 0..values.len() {
        if !fast[i].is_nan() && !slow[i].is_nan() {
            output[i] = fast[i] - slow[i];
        }
    }
    output
}

pub fn macd_signal(line: &[f64], period: usize) -> Vec<f64> {
    let mut signal = blank(line.len());
    if period == 0 || line.len() < period {
        return signal;
    }
    let Some(first) = line.iter().position(|value| !value.is_nan()) else {
        return signal;
    };
    if first + period > line.len() {
        return signal;
    }
    let mut sum = 0.0;
    for value in &line[first..first + period] {
        sum += value;
    }
    let seed = first + period - 1;
    let mut previous = sum / period as f64;
    signal[seed] = previous;
    let multiplier = 2.0 / (period as f64 + 1.0);
    for i in seed + 1..line.len() {
        if line[i].is_nan() {
            continue;
        }
        previous = (line[i] - previous) * multiplier + previous;
        signal[i] = previous;
    }
    signal
}

/// Wilder RSI.
pub fn rsi(closes: &[f64], period: usize) -> Vec<f64> {
    fn value(gain: f64, loss: f64) -> f64 {
        if loss == 0.0 {
            return 100.0;
        }
        100.0 - (100.0 / (1.0 + gain / loss))
    }

    let mut output = blank(closes.len());
    if period == 0 || closes.len() <= period {
        return output;
    }
    let mut gain = 0.0;
    let mut loss = 0.0;
    for i in 1..=period {
        let delta = closes[i] - closes[i - 1];
        if delta >= 0.0 {
            gain += delta;
        } else {
            loss -= delta;
        }
    }
    let mut average_gain = gain / period as f64;
    let mut average_loss = loss / period as f64;
    output[period] = value(average_gain, average_loss);
    for i in period + 1..closes.len() {
        let delta = closes[i] - closes[i - 1];
        let current_gain = delta.max(0.0);
        let current_loss = (-delta).max(0.0);
        average_gain = ((average_gain * (period - 1) as f64) + current_gain) / period as f64;
        average_loss = ((average_loss * (period - 1) as f64) + current_loss) / period as f64;
        output[i] = value(average_gain, average_loss);
    }
    output
}
