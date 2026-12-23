package com.agora.parity;

import com.agora.config.JacksonConfig;
import com.agora.model.MdKline;
import com.agora.service.backtest.BacktestEngine;
import com.agora.service.backtest.LiveSignalContext;
import com.agora.service.backtest.ScoreBuyStrategy;
import com.agora.service.backtest.StrategyContext;
import com.agora.service.trading.BtcDraBootstrapEntryStateReplayer;
import com.agora.service.trading.BtcDraExecutionContract;
import com.agora.service.trading.BtcDraPolicy;
import com.agora.service.trading.BtcDraProfitExitPolicy;
import com.agora.service.trading.BtcDraShadowEngine;
import com.agora.service.trading.SpotExecutionAttemptPolicy;
import com.agora.service.tradingview.TradingViewAccumulationOrderPlanner;
import com.fasterxml.jackson.databind.ObjectMapper;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.condition.EnabledIfSystemProperty;
import org.springframework.http.converter.json.Jackson2ObjectMapperBuilder;

import java.io.IOException;
import java.math.BigDecimal;
import java.math.RoundingMode;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.LocalDateTime;
import java.time.format.DateTimeFormatter;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Random;
import java.util.function.Supplier;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

/**
 * Writes the Java behaviour that the Rust rewrite must reproduce. Skipped unless
 * {@code -Dparity.out=<dir>} is given; never touches a database or the network.
 *
 * <p>Inputs are seeded synthetic bars. {@code -Dparity.klines1d} and
 * {@code -Dparity.klines1h} replace them with exported CSV files
 * ({@code open_time,open,high,low,close,volume}); such output contains real
 * data and belongs outside the repository.</p>
 */
@EnabledIfSystemProperty(named = "parity.out", matches = ".+")
class ParityFixtureExporterTest {

    private static final DateTimeFormatter SQL_TIME = DateTimeFormatter.ofPattern("yyyy-MM-dd HH:mm:ss");

    private final ObjectMapper mapper = new JacksonConfig().objectMapper(new Jackson2ObjectMapperBuilder());
    private final Path out = Path.of(System.getProperty("parity.out", "."));

    @Test
    void owner509Series() throws IOException {
        List<MdKline> bars = load("parity.klines1d",
                () -> synthetic("1d", "binance", LocalDateTime.of(2017, 8, 17, 0, 0), 3415, 509L));
        ScoreBuyStrategy strategy = new ScoreBuyStrategy();
        Map<String, Object> config = new LinkedHashMap<>(strategy.defaultExecutionConfig());
        config.put("runIntervalCode", "1d");
        config.put("tradingViewParityMode", true);
        config.put("tradingViewAllowIncompleteHistoryShadowIntents", true);

        Map<String, double[]> indicators = new BacktestEngine().buildIndicators(bars, config);
        List<String> names = List.of("rsi", "bollMid", "bollUp", "bollLow", "volumeMa20", "macdLine",
                "macdSignal", "tradingViewNnOutput", "tradingViewNnInputSum", "tradingViewNnWeight",
                "tradingViewNnBias");

        StringBuilder rows = new StringBuilder("open_time,signal," + String.join(",", names) + ",intents\n");
        Map<String, Integer> counts = new LinkedHashMap<>();
        for (int i = 0; i < bars.size(); i++) {
            LiveSignalContext.clear();
            var signal = strategy.evaluate(new StrategyContext(
                    i, bars.get(i), i > 0 ? bars.get(i - 1) : null, bars, indicators), config);
            rows.append(SQL_TIME.format(bars.get(i).getOpenTime())).append(',').append(signal);
            for (String name : names) {
                // Raw IEEE-754 bits: the comparison is exact, not a tolerance.
                rows.append(',').append(String.format("%016x", Double.doubleToLongBits(indicators.get(name)[i])));
            }
            rows.append(',');
            List<String> intents = new ArrayList<>();
            for (var intent : LiveSignalContext.getOrderIntents()) {
                intents.add(intent.reason() + ":" + (long) intent.quantity());
                counts.merge(intent.reason(), 1, Integer::sum);
            }
            rows.append(String.join("|", intents)).append('\n');
            LiveSignalContext.clear();
        }
        if (System.getProperty("parity.klines1d") == null) {
            assertEquals(3, counts.size(), "every intent type must occur at least once: " + counts);
        }
        write("owner509/bars.csv", csv(bars));
        write("owner509/series" + expPlatformSuffix() + ".csv", rows.toString());
    }

    @Test
    void draStateChain() throws Exception {
        List<MdKline> bars = load("parity.klines1h", () -> synthetic(
                "1h", "okx", LocalDateTime.of(2025, 1, 1, 0, 0),
                BtcDraPolicy.BOOTSTRAP_HISTORY_HOURS + 6000, 7L));
        boolean synthetic = System.getProperty("parity.klines1h") == null;
        Map<String, Integer> counts = draChain("dra", bars, synthetic);
        assertTrue(counts.getOrDefault("VIRTUAL_BUY_FILL", 0) > 0
                && counts.getOrDefault("VIRTUAL_SELL_FILL", 0) > 0
                && counts.getOrDefault("VIRTUAL_EXIT_DEFERRED", 0) > 0
                || !synthetic, "branches missing: " + counts);
    }

    /** A narrow slow wave: entries keep confirming but never reach the exit, filling the reference cap. */
    @Test
    void draCapacityBlocked() throws Exception {
        List<MdKline> bars = new ArrayList<>();
        LocalDateTime start = LocalDateTime.of(2025, 1, 1, 0, 0);
        double price = 100_000;
        for (int i = 0; i < BtcDraPolicy.BOOTSTRAP_HISTORY_HOURS + 6000; i++) {
            double close = 100_000 * (1 + 0.02 * StrictMath.sin(2 * StrictMath.PI * i / (24 * 40)));
            bars.add(bar("1h", "okx", start.plusHours(i), price, Math.max(price, close),
                    Math.min(price, close), close, 100));
            price = close;
        }
        Map<String, Integer> counts = draChain("dra-capacity", bars, false);
        assertTrue(counts.getOrDefault("VIRTUAL_ENTRY_BLOCKED", 0) > 0, "cap never reached: " + counts);
    }

    private Map<String, Integer> draChain(String directory, List<MdKline> bars, boolean gapAfterFirstExit)
            throws Exception {
        assertTrue(bars.size() > BtcDraPolicy.BOOTSTRAP_HISTORY_HOURS);
        BtcDraShadowEngine engine = new BtcDraShadowEngine(mapper);
        BtcDraBootstrapEntryStateReplayer replayer = new BtcDraBootstrapEntryStateReplayer();

        // Same order as BtcDraRuntimeLaneService#bootstrap, then one step per bar.
        BtcDraShadowEngine.State state = engine.initialState();
        var entry = replayer.initialState();
        int last = BtcDraPolicy.BOOTSTRAP_HISTORY_HOURS - 1;
        for (int i = 0; i < last; i++) {
            var warm = engine.warmup(state, bars.get(i));
            entry = replayer.observe(entry, bars.get(i).getOpenTime(),
                    warm.signal().dailyReversalConfirmed()).state();
            state = warm.state();
        }
        state = engine.seedBootstrapEntryState(state, entry);

        StringBuilder steps = new StringBuilder();
        Map<String, Integer> counts = new LinkedHashMap<>();
        for (int i = last; i < bars.size(); i++) {
            if (gapAfterFirstExit && counts.getOrDefault("VIRTUAL_EXIT_QUEUED", 0) == 1
                    && !counts.containsKey("VIRTUAL_EXIT_DEFERRED")
                    && state.openLots().stream().anyMatch(lot -> lot.exitQueuedAtBarOpenTime() != null)) {
                // Force the next open far below the queued exit, so the deferral branch is covered.
                MdKline next = bars.get(i);
                BigDecimal gapped = next.getOpenPrice().multiply(new BigDecimal("0.90"))
                        .setScale(8, RoundingMode.HALF_UP);
                next.setOpenPrice(gapped);
                next.setLowPrice(next.getLowPrice().min(gapped));
            }
            var result = engine.step(state, bars.get(i));
            state = result.state();
            String json = engine.stateCanonicalJson(state);
            assertEquals(json, engine.stateCanonicalJson(mapper.readValue(json, BtcDraShadowEngine.State.class)),
                    "a persisted state must survive the restore round trip");
            Map<String, Object> row = new LinkedHashMap<>();
            row.put("barIndex", i);
            row.put("stateSha256", engine.stateSha256(state));
            boolean full = (i - last) % 168 == 0 || !result.events().isEmpty();
            if (full) {
                row.put("stateCanonicalJson", json);
                row.put("signalJson", mapper.writeValueAsString(result.signal()));
                row.put("eventsJson", mapper.writeValueAsString(result.events()));
            }
            steps.append(mapper.writeValueAsString(row)).append('\n');
            result.events().forEach(event -> counts.merge(event.eventType(), 1, Integer::sum));
        }
        write(directory + "/bars.csv", csv(bars));
        write(directory + "/steps.jsonl", steps.toString());
        return counts;
    }

    /**
     * {@code Math.exp} is platform specific: an Intel routine on x86_64, fdlibm on aarch64
     * (same as {@code StrictMath}). Files that depend on it are named after the one in use.
     * On x86_64, {@code -XX:DisableIntrinsic=_dexp} selects the aarch64 behaviour.
     */
    private static String expPlatformSuffix() {
        Random random = new Random(1);
        for (int i = 0; i < 100_000; i++) {
            double x = (random.nextDouble() - 0.5) * 20;
            if (Double.doubleToLongBits(Math.exp(x)) != Double.doubleToLongBits(StrictMath.exp(x))) return "";
        }
        return "-aarch64";
    }

    /** {@code Math.exp} inputs and results as raw bits. */
    @Test
    void expVectors() throws IOException {
        Random random = new Random(509);
        double[] edges = {0.0, -0.0, 1e-300, -1e-20, 2000, -2000, Double.NaN, Double.NEGATIVE_INFINITY};
        StringBuilder out = new StringBuilder();
        for (int i = 0; i < 6000; i++) {
            double x = switch (i % 4) {
                case 0 -> (random.nextDouble() - 0.5) * 20;
                case 1 -> (random.nextDouble() - 0.5) * 2;
                case 2 -> (random.nextDouble() - 0.5) * 1200;
                default -> (random.nextDouble() - 0.5) * 80;
            };
            if (i < edges.length) x = edges[i];
            out.append(String.format("%016x %016x%n", Double.doubleToLongBits(x),
                    Double.doubleToLongBits(Math.exp(x))).replace("\r", ""));
        }
        write("math/exp" + expPlatformSuffix() + ".txt", out.toString());
    }

    @Test
    void executionArithmetic() throws IOException {
        Random random = new Random(42);
        StringBuilder cases = new StringBuilder();
        for (int i = 0; i < 400; i++) {
            BigDecimal price = decimal(random, 20_000, 150_000, 1 + random.nextInt(8));
            BigDecimal gross = decimal(random, 0.00001, 0.01, 6 + random.nextInt(7));
            BigDecimal fee = gross.multiply(new BigDecimal("0.001")).negate()
                    .setScale(8 + random.nextInt(9), RoundingMode.HALF_UP);
            String currency = new String[] {"BTC", "USDT", ""}[i % 3];
            BigDecimal feeUsdt = "USDT".equals(currency)
                    ? decimal(random, 0, 0.1, 8) : BigDecimal.ZERO;

            BigDecimal net = SpotExecutionAttemptPolicy.buyNetQuantity(
                    gross, currency.isEmpty() ? null : fee, currency, "BTC", new BigDecimal("0.002"));
            BigDecimal position = SpotExecutionAttemptPolicy.positionQuantity(net);
            line(cases, "buyNetQuantity", net, gross, currency.isEmpty() ? null : fee, currency);
            line(cases, "positionQuantity", position, net);
            BigDecimal entryPrice = SpotExecutionAttemptPolicy.effectiveBuyEntryPrice(
                    price, gross, net, feeUsdt, currency);
            line(cases, "effectiveBuyEntryPrice", entryPrice, price, gross, net, feeUsdt, currency);

            BigDecimal current = price.multiply(decimal(random, 0.9, 1.2, 6));
            line(cases, "estimatedNetReturn",
                    BtcDraExecutionContract.estimatedNetReturn(position, entryPrice, current),
                    position, entryPrice, current);
            BigDecimal tick = new BigDecimal(new String[] {"0.1", "0.01", "1"}[i % 3]);
            BigDecimal taker = decimal(random, 0, 0.003, 4);
            line(cases, "minimumSellPrice",
                    BtcDraProfitExitPolicy.minimumSellPrice(entryPrice, tick, taker),
                    entryPrice, tick, taker);
        }
        LocalDateTime time = LocalDateTime.of(2026, 1, 1, 0, 0);
        line(cases, "draBuyClientOrderId", SpotExecutionAttemptPolicy.draBuyClientOrderId(time), time);
        for (int sequence : new int[] {1, 2, 999, 1000}) {
            line(cases, "draSellClientOrderId",
                    SpotExecutionAttemptPolicy.draSellClientOrderId(time, sequence), time, sequence);
        }
        for (double[] quantities : new double[][] {{1000}, {2000}, {1000, 2000}, {5000}, {1000, 2000, 5000}}) {
            List<LiveSignalContext.OrderIntent> intents = new ArrayList<>();
            for (double quantity : quantities) {
                intents.add(new LiveSignalContext.OrderIntent("R" + (long) quantity, "label", quantity));
            }
            var plan = TradingViewAccumulationOrderPlanner.plan(
                    intents, new BigDecimal("10.0"), new BigDecimal("80.0"));
            line(cases, "accumulationPlan",
                    plan.aggregateWeight() + "|" + plan.requestedNotionalUsdt() + "|"
                            + plan.withinOrderCap() + "|" + plan.aggregateReasons(),
                    java.util.Arrays.toString(quantities));
        }
        write("execution/cases.jsonl", cases.toString());
    }

    /** One case per line; BigDecimals keep {@code toString} so scale and exponent form are compared. */
    private void line(StringBuilder target, String function, Object result, Object... arguments)
            throws IOException {
        Map<String, Object> row = new LinkedHashMap<>();
        row.put("fn", function);
        List<String> args = new ArrayList<>();
        for (Object argument : arguments) args.add(argument == null ? null : argument.toString());
        row.put("args", args);
        row.put("out", result.toString());
        target.append(mapper.writeValueAsString(row)).append('\n');
    }

    private static BigDecimal decimal(Random random, double low, double high, int scale) {
        return BigDecimal.valueOf(low + random.nextDouble() * (high - low)).setScale(scale, RoundingMode.HALF_UP);
    }

    /**
     * Trending random walk with occasional capitulation bars, so that every
     * strategy branch is exercised. Scales match what MySQL returns.
     */
    private static List<MdKline> synthetic(String interval, String source, LocalDateTime start,
                                           int count, long seed) {
        Random random = new Random(seed);
        boolean daily = "1d".equals(interval);
        double volatility = daily ? 0.03 : 0.006;
        double price = 4000;
        double drift = 0;
        List<MdKline> bars = new ArrayList<>(count);
        for (int i = 0; i < count; i++) {
            if (i % (daily ? 90 : 700) == 0) drift = (random.nextDouble() - 0.42) * volatility * 0.3;
            boolean capitulation = random.nextInt(daily ? 25 : 400) == 0;
            double open = price;
            double close = open * (1 + drift + random.nextGaussian() * volatility
                    - (capitulation ? volatility * 3 : 0));
            double high = Math.max(open, close) * (1 + random.nextDouble() * volatility);
            double low = Math.min(open, close) * (1 - random.nextDouble() * volatility * (capitulation ? 4 : 1));
            double volume = 100 + random.nextDouble() * 900 * (capitulation ? 6 : 1);
            bars.add(bar(interval, source, daily ? start.plusDays(i) : start.plusHours(i),
                    open, high, low, close, volume));
            price = close;
        }
        return bars;
    }

    private static MdKline bar(String interval, String source, LocalDateTime openTime,
                               double open, double high, double low, double close, double volume) {
        MdKline bar = new MdKline();
        bar.setSymbol("BTCUSDT");
        bar.setIntervalCode(interval);
        bar.setSource(source);
        bar.setOpenTime(openTime);
        bar.setCloseTime("1d".equals(interval) ? openTime.plusDays(1) : openTime.plusHours(1));
        bar.setOpenPrice(column(open, 8));
        bar.setHighPrice(column(high, 8));
        bar.setLowPrice(column(low, 8));
        bar.setClosePrice(column(close, 8));
        bar.setVolume(column(volume, 10));
        return bar;
    }

    private static BigDecimal column(double value, int scale) {
        return BigDecimal.valueOf(value).setScale(scale, RoundingMode.HALF_UP);
    }

    private static List<MdKline> load(String property, Supplier<List<MdKline>> fallback) throws IOException {
        String file = System.getProperty(property);
        if (file == null || file.isBlank()) return fallback.get();
        boolean daily = property.endsWith("1d");
        List<MdKline> bars = new ArrayList<>();
        for (String row : Files.readAllLines(Path.of(file), StandardCharsets.UTF_8)) {
            if (row.isBlank() || row.startsWith("open_time")) continue;
            String[] cell = row.split("[,\t]");
            MdKline bar = new MdKline();
            bar.setSymbol("BTCUSDT");
            bar.setIntervalCode(daily ? "1d" : "1h");
            bar.setSource(daily ? "binance" : "okx");
            bar.setOpenTime(LocalDateTime.parse(cell[0], SQL_TIME));
            bar.setCloseTime(daily ? bar.getOpenTime().plusDays(1) : bar.getOpenTime().plusHours(1));
            bar.setOpenPrice(new BigDecimal(cell[1]));
            bar.setHighPrice(new BigDecimal(cell[2]));
            bar.setLowPrice(new BigDecimal(cell[3]));
            bar.setClosePrice(new BigDecimal(cell[4]));
            bar.setVolume(new BigDecimal(cell[5]));
            bars.add(bar);
        }
        return bars;
    }

    private static String csv(List<MdKline> bars) {
        StringBuilder text = new StringBuilder("open_time,open,high,low,close,volume\n");
        for (MdKline bar : bars) {
            text.append(SQL_TIME.format(bar.getOpenTime())).append(',')
                    .append(bar.getOpenPrice().toPlainString()).append(',')
                    .append(bar.getHighPrice().toPlainString()).append(',')
                    .append(bar.getLowPrice().toPlainString()).append(',')
                    .append(bar.getClosePrice().toPlainString()).append(',')
                    .append(bar.getVolume().toPlainString()).append('\n');
        }
        return text.toString();
    }

    private void write(String name, String content) throws IOException {
        Path target = out.resolve(name);
        Files.createDirectories(target.getParent());
        Files.writeString(target, content, StandardCharsets.UTF_8);
    }
}
