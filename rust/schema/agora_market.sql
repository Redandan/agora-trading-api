
/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
/*!40101 SET @OLD_CHARACTER_SET_RESULTS=@@CHARACTER_SET_RESULTS */;
/*!40101 SET @OLD_COLLATION_CONNECTION=@@COLLATION_CONNECTION */;
/*!50503 SET NAMES utf8mb4 */;
/*!40103 SET @OLD_TIME_ZONE=@@TIME_ZONE */;
/*!40103 SET TIME_ZONE='+00:00' */;
/*!40014 SET @OLD_UNIQUE_CHECKS=@@UNIQUE_CHECKS, UNIQUE_CHECKS=0 */;
/*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */;
/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;
/*!40111 SET @OLD_SQL_NOTES=@@SQL_NOTES, SQL_NOTES=0 */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `ai_task` (
  `completed_at` datetime(6) DEFAULT NULL,
  `created_at` datetime(6) DEFAULT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `started_at` datetime(6) DEFAULT NULL,
  `updated_at` datetime(6) DEFAULT NULL,
  `assignee_id` varchar(120) DEFAULT NULL,
  `requested_by` varchar(120) DEFAULT NULL,
  `error_message` text,
  `objective` text NOT NULL,
  `params_json` text,
  `result_summary` text,
  `assignee_type` enum('AGORA_INTERNAL','CODEX','SIRIN') NOT NULL,
  `priority` enum('HIGH','LOW','NORMAL') NOT NULL,
  `status` enum('ACCEPTED','ASSIGNED','CANCELLED','FAILED','NEEDS_REVIEW','QUEUED','REJECTED','RUNNING') NOT NULL,
  `task_type` enum('KB_PUBLISH_REVIEW','SIRIN_BROWSER_TEST','SIRIN_RESEARCH_SENTINEL_MONITOR_STATUS','SIRIN_RESEARCH_SENTINEL_RUN_ONCE') NOT NULL,
  PRIMARY KEY (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `ai_task_artifact` (
  `created_at` datetime(6) DEFAULT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `task_id` bigint NOT NULL,
  `metadata_json` text,
  `uri_or_value` text NOT NULL,
  `artifact_type` enum('HTML_REPORT','INBOX_ID','JSON_PAYLOAD','KB_TOPIC','LOG') NOT NULL,
  PRIMARY KEY (`id`),
  KEY `FKexgmgbs5qqrmgc10snaat8p0i` (`task_id`),
  CONSTRAINT `FKexgmgbs5qqrmgc10snaat8p0i` FOREIGN KEY (`task_id`) REFERENCES `ai_task` (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `ai_task_review` (
  `created_at` datetime(6) DEFAULT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `task_id` bigint NOT NULL,
  `reviewed_by` varchar(120) DEFAULT NULL,
  `review_note` text,
  `review_status` enum('ACCEPTED','CONVERT_TO_ISSUE','NEEDS_MORE_SOURCES','REJECTED') NOT NULL,
  PRIMARY KEY (`id`),
  KEY `FKqbacmjsl3gpc9tqq97y3uggjg` (`task_id`),
  CONSTRAINT `FKqbacmjsl3gpc9tqq97y3uggjg` FOREIGN KEY (`task_id`) REFERENCES `ai_task` (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `ai_token_usage_daily` (
  `error_count` int NOT NULL,
  `req_count` int NOT NULL,
  `stat_date` date NOT NULL,
  `complete_tok` bigint NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `prompt_tok` bigint NOT NULL,
  `updated_at` datetime(6) DEFAULT NULL,
  `model` varchar(100) NOT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `uk_date_model` (`stat_date`,`model`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_autonomous_exploration_loop_transition` (
  `created_at` datetime(6) NOT NULL,
  `decision_id` bigint DEFAULT NULL,
  `generated_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `strategy_id` bigint NOT NULL,
  `tiny_live_execution_id` bigint DEFAULT NULL,
  `side` varchar(16) NOT NULL,
  `symbol` varchar(20) NOT NULL,
  `previous_state` varchar(64) DEFAULT NULL,
  `state` varchar(64) NOT NULL,
  `reason` varchar(500) DEFAULT NULL,
  `blockers_json` json DEFAULT NULL,
  `warnings_json` json DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_auto_explore_loop_generated` (`generated_at`),
  KEY `idx_auto_explore_loop_scope_generated` (`symbol`,`strategy_id`,`side`,`generated_at`),
  KEY `idx_auto_explore_loop_state_generated` (`state`,`generated_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_backtest_result` (
  `benchmark_return` decimal(12,6) DEFAULT NULL,
  `fee_rate` decimal(12,6) NOT NULL,
  `final_capital` decimal(20,8) NOT NULL,
  `initial_capital` decimal(20,8) NOT NULL,
  `market_close_price` decimal(20,8) DEFAULT NULL,
  `market_high_price` decimal(20,8) DEFAULT NULL,
  `market_low_price` decimal(20,8) DEFAULT NULL,
  `market_open_price` decimal(20,8) DEFAULT NULL,
  `market_price_change_pct` decimal(12,6) DEFAULT NULL,
  `market_volatility_pct` decimal(12,6) DEFAULT NULL,
  `max_drawdown` decimal(12,6) NOT NULL,
  `sharpe_ratio` decimal(12,6) DEFAULT NULL,
  `total_return` decimal(12,6) NOT NULL,
  `trade_count` int NOT NULL,
  `win_rate` decimal(12,6) NOT NULL,
  `created_at` datetime(6) NOT NULL,
  `end_time` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `start_time` datetime(6) NOT NULL,
  `strategy_id` bigint NOT NULL,
  `updated_at` datetime(6) NOT NULL,
  `interval_code` varchar(10) NOT NULL,
  `market_trend` varchar(10) DEFAULT NULL,
  `kline_source` varchar(16) DEFAULT NULL,
  `symbol` varchar(30) NOT NULL,
  `config_snapshot_json` longtext,
  `diagnostic_logs_json` longtext,
  `trades_json` longtext,
  PRIMARY KEY (`id`),
  KEY `idx_bt_result_strategy_created` (`strategy_id`,`created_at`),
  CONSTRAINT `FK7uifxmykudfpdk7r081lv8dwl` FOREIGN KEY (`strategy_id`) REFERENCES `bt_strategy` (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_backtest_trade` (
  `adx14` decimal(10,4) DEFAULT NULL,
  `atr_pct` decimal(12,8) DEFAULT NULL,
  `bb_width_pct` decimal(12,8) DEFAULT NULL,
  `borrowing_cost` decimal(20,8) NOT NULL,
  `close_vs_ema50_pct` decimal(12,8) DEFAULT NULL,
  `dd_20bar_pct` decimal(10,6) DEFAULT NULL,
  `dd_50bar_pct` decimal(10,6) DEFAULT NULL,
  `dist_from_ema200_pct` decimal(12,8) DEFAULT NULL,
  `ema20_slope_pct` decimal(12,8) DEFAULT NULL,
  `entry_price` decimal(20,8) NOT NULL,
  `exit_price` decimal(20,8) DEFAULT NULL,
  `gross_pnl` decimal(20,8) DEFAULT NULL,
  `htf_dist_ema50_pct` decimal(12,8) DEFAULT NULL,
  `htf_momentum_50bar_pct` decimal(12,8) DEFAULT NULL,
  `htf_trend_up` tinyint DEFAULT NULL,
  `momentum_50bar_pct` decimal(12,8) DEFAULT NULL,
  `net_pnl` decimal(20,8) DEFAULT NULL,
  `quantity` decimal(28,10) NOT NULL,
  `range_pct_50bar` decimal(10,6) DEFAULT NULL,
  `realized_vol_20bar` decimal(12,8) DEFAULT NULL,
  `released_notional` decimal(20,8) DEFAULT NULL,
  `return_pct` decimal(12,6) DEFAULT NULL,
  `rsi14` decimal(10,4) DEFAULT NULL,
  `trade_idx` int NOT NULL,
  `volume_ratio_ma20` decimal(12,6) DEFAULT NULL,
  `backtest_id` bigint NOT NULL,
  `entry_time` datetime(6) NOT NULL,
  `exit_time` datetime(6) DEFAULT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `exit_reason` varchar(32) DEFAULT NULL,
  `side` enum('LONG','SHORT') NOT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `uk_backtest_idx` (`backtest_id`,`trade_idx`),
  KEY `idx_backtest` (`backtest_id`),
  KEY `idx_entry_time` (`entry_time`),
  KEY `idx_side_exit_reason` (`side`,`exit_reason`),
  CONSTRAINT `FKnvaq124qslgjbn5ixrhu5q44n` FOREIGN KEY (`backtest_id`) REFERENCES `bt_backtest_result` (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_decision_audit` (
  `bar_open_time` datetime(6) DEFAULT NULL,
  `event_time` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `live_signal_id` bigint DEFAULT NULL,
  `strategy_id` bigint DEFAULT NULL,
  `interval_code` varchar(10) DEFAULT NULL,
  `outcome` varchar(16) NOT NULL,
  `symbol` varchar(20) DEFAULT NULL,
  `event_type` varchar(32) NOT NULL,
  `blocker` varchar(64) DEFAULT NULL,
  `reason` varchar(500) DEFAULT NULL,
  `context_json` json DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_audit_time` (`event_time`),
  KEY `idx_audit_strat_time` (`strategy_id`,`event_time`),
  KEY `idx_audit_symbol_time` (`symbol`,`event_time`),
  KEY `idx_audit_event_time` (`event_type`,`event_time`),
  KEY `idx_audit_live_signal` (`live_signal_id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_funding_arb` (
  `accumulated_funding` decimal(20,8) NOT NULL,
  `exit_threshold` decimal(8,6) NOT NULL,
  `funding_periods` int NOT NULL,
  `hint_gated` bit(1) NOT NULL,
  `min_funding_rate` decimal(8,6) NOT NULL,
  `notional_usdt` decimal(20,8) NOT NULL,
  `perp_contract_qty` decimal(20,8) DEFAULT NULL,
  `perp_entry_price` decimal(20,8) DEFAULT NULL,
  `perp_exit_price` decimal(20,8) DEFAULT NULL,
  `realized_pnl` decimal(20,8) DEFAULT NULL,
  `spot_entry_price` decimal(20,8) DEFAULT NULL,
  `spot_exit_price` decimal(20,8) DEFAULT NULL,
  `spot_qty` decimal(20,8) DEFAULT NULL,
  `target_profit_usdt` decimal(10,2) DEFAULT NULL,
  `closed_at` datetime(6) DEFAULT NULL,
  `created_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `opened_at` datetime(6) DEFAULT NULL,
  `updated_at` datetime(6) NOT NULL,
  `status` varchar(20) NOT NULL,
  `symbol` varchar(20) NOT NULL,
  `perp_close_order_id` varchar(50) DEFAULT NULL,
  `perp_open_order_id` varchar(50) DEFAULT NULL,
  `spot_buy_order_id` varchar(50) DEFAULT NULL,
  `spot_sell_order_id` varchar(50) DEFAULT NULL,
  `close_reason` varchar(200) DEFAULT NULL,
  `regime_whitelist` varchar(200) NOT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_fa_status` (`status`,`symbol`),
  KEY `idx_fa_symbol_open` (`symbol`,`opened_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_grid` (
  `auto_rebalance` bit(1) NOT NULL,
  `closed_pair_count` int NOT NULL,
  `enabled` bit(1) NOT NULL,
  `grid_count` int NOT NULL,
  `hint_gated` bit(1) NOT NULL,
  `max_rebalance_count` int NOT NULL,
  `min_hours_outside` int NOT NULL,
  `per_level_usdt` decimal(10,2) NOT NULL,
  `price_lower` decimal(20,8) NOT NULL,
  `price_upper` decimal(20,8) NOT NULL,
  `rebalance_count` int NOT NULL,
  `rebalance_trigger_pct` double NOT NULL,
  `stop_out_pct` decimal(5,4) DEFAULT NULL,
  `total_realized_pnl` decimal(20,8) NOT NULL,
  `closed_at` datetime(6) DEFAULT NULL,
  `created_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `last_rebalance_at` datetime(6) DEFAULT NULL,
  `outside_range_since` datetime(6) DEFAULT NULL,
  `paused_at` datetime(6) DEFAULT NULL,
  `updated_at` datetime(6) NOT NULL,
  `symbol` varchar(20) NOT NULL,
  `paused_reason` varchar(200) DEFAULT NULL,
  `regime_whitelist` varchar(200) NOT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_bt_grid_enabled` (`enabled`,`closed_at`,`symbol`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_grid_level` (
  `filled_price` decimal(20,8) DEFAULT NULL,
  `filled_qty` decimal(20,8) DEFAULT NULL,
  `level_index` int NOT NULL,
  `paired_sell_price` decimal(20,8) DEFAULT NULL,
  `price` decimal(20,8) NOT NULL,
  `realized_pnl` decimal(20,8) DEFAULT NULL,
  `retry_count` int NOT NULL,
  `closed_at` datetime(6) DEFAULT NULL,
  `created_at` datetime(6) NOT NULL,
  `filled_at` datetime(6) DEFAULT NULL,
  `grid_id` bigint NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `intent_at` datetime(6) DEFAULT NULL,
  `status` varchar(20) NOT NULL,
  `buy_order_id` varchar(50) DEFAULT NULL,
  `sell_order_id` varchar(50) DEFAULT NULL,
  `error_message` varchar(500) DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_bt_grid_level_grid` (`grid_id`,`status`),
  KEY `idx_bt_grid_level_price` (`grid_id`,`price`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_live_signal` (
  `actual_entry_price` decimal(20,8) DEFAULT NULL,
  `auto_traded` bit(1) DEFAULT NULL,
  `entry_price` decimal(20,8) NOT NULL,
  `exit_price` decimal(20,8) DEFAULT NULL,
  `nn_output` decimal(6,4) NOT NULL,
  `oco_qty` decimal(20,8) DEFAULT NULL,
  `realized_pnl` decimal(20,8) DEFAULT NULL,
  `score` decimal(6,4) NOT NULL,
  `suggested_sl` decimal(20,8) DEFAULT NULL,
  `suggested_tp` decimal(20,8) DEFAULT NULL,
  `traded_qty` decimal(20,8) DEFAULT NULL,
  `trailing_atr` decimal(12,6) DEFAULT NULL,
  `trailing_high` decimal(20,8) DEFAULT NULL,
  `side` varchar(5) DEFAULT 'LONG',
  `bar_open_time` datetime(6) NOT NULL,
  `created_at` datetime(6) NOT NULL,
  `exit_time` datetime(6) DEFAULT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `last_aging_alert_at` datetime(6) DEFAULT NULL,
  `notified_at` datetime(6) DEFAULT NULL,
  `oco_order_list_id` bigint DEFAULT NULL,
  `strategy_id` bigint NOT NULL,
  `trailing_last_transition_at` datetime(6) DEFAULT NULL,
  `interval_code` varchar(10) NOT NULL,
  `symbol` varchar(20) NOT NULL,
  `trailing_state` varchar(20) DEFAULT NULL,
  `exchange_order_id` varchar(50) DEFAULT NULL,
  `exit_reason` varchar(50) DEFAULT NULL,
  `filter_reason` varchar(500) DEFAULT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `idx_bt_live_signal_unique` (`strategy_id`,`symbol`,`interval_code`,`bar_open_time`),
  KEY `idx_bt_live_signal_notified_at` (`notified_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_oco_adjustment_audit` (
  `new_qty` decimal(20,8) DEFAULT NULL,
  `new_sl` decimal(20,8) DEFAULT NULL,
  `new_tp` decimal(20,8) DEFAULT NULL,
  `old_qty` decimal(20,8) DEFAULT NULL,
  `old_sl` decimal(20,8) DEFAULT NULL,
  `old_tp` decimal(20,8) DEFAULT NULL,
  `side` varchar(5) NOT NULL,
  `created_at` datetime(6) NOT NULL,
  `effective_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `live_signal_id` bigint NOT NULL,
  `new_oco_order_list_id` bigint DEFAULT NULL,
  `old_oco_order_list_id` bigint DEFAULT NULL,
  `strategy_id` bigint DEFAULT NULL,
  `symbol` varchar(20) NOT NULL,
  `action` varchar(32) NOT NULL,
  `source` varchar(64) NOT NULL,
  `reason` varchar(500) DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_oco_audit_signal_time` (`live_signal_id`,`effective_at`),
  KEY `idx_oco_audit_symbol_time` (`symbol`,`effective_at`),
  KEY `idx_oco_audit_new_oco` (`new_oco_order_list_id`),
  KEY `idx_oco_audit_old_oco` (`old_oco_order_list_id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_runtime_decision_evidence` (
  `intent_created` bit(1) DEFAULT NULL,
  `oco_plan_created` bit(1) DEFAULT NULL,
  `order_sent` bit(1) DEFAULT NULL,
  `score` double DEFAULT NULL,
  `threshold_value` double DEFAULT NULL,
  `created_at` datetime(6) DEFAULT NULL,
  `decision_id` bigint NOT NULL,
  `evidence_time` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `live_signal_id` bigint DEFAULT NULL,
  `strategy_id` bigint DEFAULT NULL,
  `updated_at` datetime(6) DEFAULT NULL,
  `interval_code` varchar(10) DEFAULT NULL,
  `side` varchar(16) DEFAULT NULL,
  `symbol` varchar(20) DEFAULT NULL,
  `execution_mode` varchar(32) DEFAULT NULL,
  `fear_greed_mode` varchar(32) DEFAULT NULL,
  `decision` varchar(64) DEFAULT NULL,
  `final_outcome` varchar(64) NOT NULL,
  `freshness_state` varchar(64) DEFAULT NULL,
  `policy_mode` varchar(64) DEFAULT NULL,
  `selected_action` varchar(64) NOT NULL,
  `signal_source` varchar(64) DEFAULT NULL,
  `oco_order_list_id` varchar(100) DEFAULT NULL,
  `suppression_reason` varchar(128) DEFAULT NULL,
  `terminal_blocker` varchar(128) DEFAULT NULL,
  `policy_reason` varchar(500) DEFAULT NULL,
  `reason` varchar(500) DEFAULT NULL,
  `blocker_reason` varchar(255) DEFAULT NULL,
  `ev_result_json` json DEFAULT NULL,
  `execution_preview_json` json DEFAULT NULL,
  `exposure_snapshot_json` json DEFAULT NULL,
  `features_snapshot_json` json DEFAULT NULL,
  `policy_inputs_json` json DEFAULT NULL,
  `risk_gate_result_json` json DEFAULT NULL,
  `tqs_json` json DEFAULT NULL,
  `tqs_result_json` json DEFAULT NULL,
  `warnings_json` json DEFAULT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `UK2atkk1hrelv9ras5iljg4lmgr` (`decision_id`),
  KEY `idx_rt_decision_evidence_time` (`evidence_time`),
  KEY `idx_rt_decision_evidence_symbol_time` (`symbol`,`evidence_time`),
  KEY `idx_rt_decision_evidence_strategy_time` (`strategy_id`,`evidence_time`),
  KEY `idx_rt_decision_evidence_action_time` (`selected_action`,`evidence_time`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_spot_execution_attempt` (
  `applied_fee_usdt` decimal(30,12) NOT NULL,
  `applied_fill_quantity` decimal(30,12) NOT NULL,
  `applied_gross_quote_amount` decimal(30,12) NOT NULL,
  `attempt_sequence` int NOT NULL,
  `average_price` decimal(30,12) DEFAULT NULL,
  `fee_usdt` decimal(30,12) DEFAULT NULL,
  `gross_fill_quantity` decimal(30,12) DEFAULT NULL,
  `gross_quote_amount` decimal(30,12) DEFAULT NULL,
  `net_fill_quantity` decimal(30,12) DEFAULT NULL,
  `remaining_lot_quantity` decimal(30,12) DEFAULT NULL,
  `requested_base_quantity` decimal(30,12) DEFAULT NULL,
  `requested_quote_amount` decimal(30,12) DEFAULT NULL,
  `signed_fee_amount` decimal(30,12) DEFAULT NULL,
  `created_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `live_signal_id` bigint NOT NULL,
  `provider_accepted_at` datetime(6) DEFAULT NULL,
  `reconciled_at` datetime(6) DEFAULT NULL,
  `signal_bar_open_time` datetime(6) NOT NULL,
  `submitted_at` datetime(6) DEFAULT NULL,
  `trigger_bar_open_time` datetime(6) NOT NULL,
  `updated_at` datetime(6) NOT NULL,
  `version` bigint NOT NULL,
  `provider` varchar(16) NOT NULL,
  `fee_currency` varchar(20) DEFAULT NULL,
  `client_order_id` varchar(32) NOT NULL,
  `strategy_contract` varchar(96) NOT NULL,
  `provider_order_id` varchar(128) DEFAULT NULL,
  `last_reconciliation_error` varchar(500) DEFAULT NULL,
  `provider_receipt_json` json DEFAULT NULL,
  `fee_reconciliation_status` enum('NOT_APPLICABLE','PENDING','RECONCILED') NOT NULL,
  `side` enum('BUY','SELL') NOT NULL,
  `state` enum('PROVIDER_ACCEPTED','RECONCILED_FILLED','RECONCILED_PARTIAL','REJECTED','RESERVED','SUBMISSION_UNKNOWN','SUBMITTING') NOT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `uk_spot_exec_attempt_sequence` (`live_signal_id`,`side`,`attempt_sequence`),
  UNIQUE KEY `uk_spot_exec_attempt_client_order` (`client_order_id`),
  UNIQUE KEY `uk_spot_exec_attempt_provider_order` (`provider`,`provider_order_id`),
  KEY `idx_spot_exec_attempt_state_updated` (`state`,`updated_at`),
  KEY `idx_spot_exec_attempt_live_signal` (`live_signal_id`,`created_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_strategy` (
  `ai_generated` bit(1) NOT NULL,
  `enabled` bit(1) NOT NULL,
  `created_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `updated_at` datetime(6) NOT NULL,
  `kline_source` varchar(16) NOT NULL,
  `discovery_batch` varchar(50) DEFAULT NULL,
  `strategy_type` varchar(50) NOT NULL,
  `config_fingerprint` varchar(64) DEFAULT NULL,
  `alpha_source` varchar(100) DEFAULT NULL,
  `name` varchar(100) NOT NULL,
  `symbols` varchar(200) DEFAULT NULL,
  `notes` varchar(1000) DEFAULT NULL,
  `trigger_conditions` text,
  `config_json` text NOT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_bt_strategy_ai_fingerprint` (`ai_generated`,`config_fingerprint`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_tiny_live_event_risk_override_token` (
  `notional_usdt` decimal(20,8) NOT NULL,
  `created_at` datetime(6) NOT NULL,
  `expires_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `strategy_id` bigint NOT NULL,
  `used_at` datetime(6) DEFAULT NULL,
  `side` varchar(16) NOT NULL,
  `symbol` varchar(20) NOT NULL,
  `status` varchar(32) NOT NULL,
  `token_id` varchar(80) NOT NULL,
  `preview_hash` varchar(128) NOT NULL,
  `token_hash` varchar(128) NOT NULL,
  `reason` varchar(500) NOT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `idx_tiny_live_event_override_token_hash` (`token_hash`),
  KEY `idx_tiny_live_event_override_created` (`created_at`),
  KEY `idx_tiny_live_event_override_scope` (`symbol`,`strategy_id`,`created_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `bt_tiny_live_execution_audit` (
  `entry_price` decimal(20,8) DEFAULT NULL,
  `event_risk_override_used` bit(1) NOT NULL,
  `expected_r` decimal(20,8) DEFAULT NULL,
  `max_loss_usdt` decimal(20,8) DEFAULT NULL,
  `notional_usdt` decimal(20,8) DEFAULT NULL,
  `oco_attached` bit(1) NOT NULL,
  `order_sent` bit(1) NOT NULL,
  `qty` decimal(20,8) DEFAULT NULL,
  `sl_price` decimal(20,8) DEFAULT NULL,
  `tp_price` decimal(20,8) DEFAULT NULL,
  `created_at` datetime(6) NOT NULL,
  `decision_audit_id` bigint DEFAULT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `live_signal_id` bigint DEFAULT NULL,
  `oco_algo_id` bigint DEFAULT NULL,
  `runtime_evidence_id` bigint DEFAULT NULL,
  `strategy_id` bigint NOT NULL,
  `updated_at` datetime(6) DEFAULT NULL,
  `side` varchar(16) NOT NULL,
  `symbol` varchar(20) NOT NULL,
  `approval_token_type` varchar(40) DEFAULT NULL,
  `approval_mode` varchar(64) DEFAULT NULL,
  `auto_approval_policy_version` varchar(64) DEFAULT NULL,
  `policy_mode` varchar(64) DEFAULT NULL,
  `status` varchar(64) NOT NULL,
  `tqs_band` varchar(64) DEFAULT NULL,
  `preview_token_id` varchar(80) DEFAULT NULL,
  `approval_token_id` varchar(100) DEFAULT NULL,
  `order_id` varchar(100) DEFAULT NULL,
  `approval_token_hash` varchar(128) NOT NULL,
  `preview_hash` varchar(128) NOT NULL,
  `denial_reason` varchar(500) DEFAULT NULL,
  `human_reason` varchar(500) DEFAULT NULL,
  `blockers_json` json DEFAULT NULL,
  `receipt_json` json DEFAULT NULL,
  `warnings_json` json DEFAULT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `UK6v7s3hj07qxmjgnpk4b28cd0i` (`approval_token_hash`),
  KEY `idx_tiny_live_exec_created` (`created_at`),
  KEY `idx_tiny_live_exec_symbol_strategy` (`symbol`,`strategy_id`,`created_at`),
  KEY `idx_tiny_live_exec_status` (`status`,`created_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `gemini_market_hint` (
  `adx_adjust` decimal(5,2) NOT NULL,
  `allow_short` bit(1) NOT NULL,
  `confidence` decimal(3,2) NOT NULL,
  `sl_multiplier` decimal(6,3) NOT NULL,
  `tp_multiplier` decimal(6,3) NOT NULL,
  `created_at` datetime(6) NOT NULL,
  `expires_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `timeframe` varchar(10) NOT NULL,
  `style_hint` varchar(20) NOT NULL,
  `symbol` varchar(20) NOT NULL,
  `regime` varchar(30) NOT NULL,
  `persona_votes` json NOT NULL,
  `reasoning` text NOT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_gmh_symbol_tf_expires` (`symbol`,`timeframe`,`expires_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `hint_override` (
  `adx_adjust` decimal(5,2) DEFAULT NULL,
  `allow_short` bit(1) DEFAULT NULL,
  `priority` smallint NOT NULL,
  `sl_multiplier` decimal(6,3) DEFAULT NULL,
  `tp_multiplier` decimal(6,3) DEFAULT NULL,
  `created_at` datetime(6) NOT NULL,
  `expires_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `revoked_at` datetime(6) DEFAULT NULL,
  `timeframe` varchar(10) NOT NULL,
  `style_hint` varchar(20) DEFAULT NULL,
  `symbol` varchar(20) NOT NULL,
  `regime` varchar(30) DEFAULT NULL,
  `created_by` varchar(64) NOT NULL,
  `reason` varchar(500) NOT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_ho_active` (`symbol`,`timeframe`,`expires_at`,`revoked_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `indicator_alert_state` (
  `last_score` int DEFAULT NULL,
  `entered_at` datetime(6) DEFAULT NULL,
  `last_fired_at` datetime(6) DEFAULT NULL,
  `updated_at` datetime(6) NOT NULL,
  `state` varchar(16) NOT NULL,
  `indicator_name` varchar(64) NOT NULL,
  PRIMARY KEY (`indicator_name`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `market_flip_ai_analysis` (
  `confidence` decimal(3,2) NOT NULL,
  `latency_ms` int DEFAULT NULL,
  `tokens_used` int DEFAULT NULL,
  `analyzed_at` datetime(6) NOT NULL,
  `event_id` bigint NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `decision` varchar(32) NOT NULL,
  `provider` varchar(64) NOT NULL,
  `reasoning` text,
  PRIMARY KEY (`id`),
  KEY `idx_mfaa_event` (`event_id`),
  KEY `idx_mfaa_provider_analyzed` (`provider`,`analyzed_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `market_flip_config` (
  `delta_threshold` decimal(10,4) DEFAULT NULL,
  `enabled` bit(1) NOT NULL,
  `threshold_hi` decimal(10,4) DEFAULT NULL,
  `threshold_lo` decimal(10,4) DEFAULT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `updated_at` datetime(6) NOT NULL,
  `symbol` varchar(20) NOT NULL,
  `indicator` varchar(32) NOT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `uk_mfc_symbol_indicator` (`symbol`,`indicator`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `market_flip_decision` (
  `decided_at` datetime(6) NOT NULL,
  `event_id` bigint NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `consensus_type` varchar(32) NOT NULL,
  `final_decision` varchar(32) NOT NULL,
  `decider` varchar(128) NOT NULL,
  `action_taken_json` text,
  `summary` text,
  PRIMARY KEY (`id`),
  UNIQUE KEY `UKku7s06eanvlk11t6r1ibyvb2m` (`event_id`),
  KEY `idx_mfd_decided` (`decided_at`),
  KEY `idx_mfd_decider` (`decider`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `market_flip_event` (
  `current_value` decimal(10,4) NOT NULL,
  `delta_value` decimal(10,4) NOT NULL,
  `prev_value` decimal(10,4) NOT NULL,
  `detected_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `reviewed_at` datetime(6) DEFAULT NULL,
  `symbol` varchar(20) NOT NULL,
  `indicator` varchar(32) NOT NULL,
  `status` varchar(32) NOT NULL,
  `threshold_crossed` varchar(32) DEFAULT NULL,
  `context_json` json DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_mfe_status_detected` (`status`,`detected_at`),
  KEY `idx_mfe_symbol_detected` (`symbol`,`detected_at`),
  KEY `idx_mfe_indicator_detected` (`indicator`,`detected_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `market_indicator_history` (
  `error_flag` bit(1) NOT NULL,
  `value` decimal(12,6) NOT NULL,
  `captured_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `symbol` varchar(20) NOT NULL,
  `indicator` varchar(32) NOT NULL,
  `error_reason` varchar(255) DEFAULT NULL,
  `metadata_json` json DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_mih_sym_ind_captured` (`symbol`,`indicator`,`captured_at` DESC),
  KEY `idx_mih_sym_ind_err_captured_value` (`symbol`,`indicator`,`error_flag`,`captured_at` DESC,`value`),
  KEY `idx_mih_captured` (`captured_at` DESC)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `md_kline` (
  `close_price` decimal(20,8) NOT NULL,
  `high_price` decimal(20,8) NOT NULL,
  `low_price` decimal(20,8) NOT NULL,
  `open_price` decimal(20,8) NOT NULL,
  `volume` decimal(28,10) NOT NULL,
  `close_time` datetime(6) NOT NULL,
  `created_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `open_time` datetime(6) NOT NULL,
  `updated_at` datetime(6) NOT NULL,
  `interval_code` varchar(10) NOT NULL,
  `source` varchar(10) NOT NULL,
  `symbol` varchar(30) NOT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_md_kline_symbol_interval_open_time` (`symbol`,`interval_code`,`open_time`),
  KEY `idx_md_kline_sym_int_src_open` (`symbol`,`interval_code`,`source`,`open_time`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `meta_control_attribution` (
  `actual_pnl` decimal(20,6) NOT NULL,
  `actual_trade_count` int NOT NULL,
  `alpha_contribution` decimal(20,6) NOT NULL,
  `counterfactual_pnl` decimal(20,6) NOT NULL,
  `counterfactual_trade_count` int NOT NULL,
  `computed_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `override_id` bigint NOT NULL,
  `strategy_id` bigint NOT NULL,
  `window_end` datetime(6) NOT NULL,
  `window_start` datetime(6) NOT NULL,
  `interval_code` varchar(16) NOT NULL,
  `symbol` varchar(32) NOT NULL,
  `error_message` text,
  `computation_status` enum('BACKTEST_FAILED','INSUFFICIENT_DATA','SCOPE_TOO_BROAD','SUCCESS') NOT NULL,
  `override_type` enum('HINT_OVERRIDE','STRATEGY_PAUSE') NOT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `uk_attr_override` (`override_type`,`override_id`),
  KEY `idx_attr_strategy_time` (`strategy_id`,`computed_at`),
  KEY `idx_attr_status` (`computation_status`,`computed_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `polymarket_alert_log` (
  `btc_pct_change_4h` decimal(8,4) DEFAULT NULL,
  `btc_price_4h_later` decimal(12,2) DEFAULT NULL,
  `btc_price_at_alert` decimal(12,2) DEFAULT NULL,
  `largest_single_bet` decimal(18,2) DEFAULT NULL,
  `prob_after` decimal(5,4) DEFAULT NULL,
  `prob_before` decimal(5,4) DEFAULT NULL,
  `prob_delta` decimal(5,4) DEFAULT NULL,
  `volume_spike_ratio` decimal(8,2) DEFAULT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `notified_at` datetime(6) NOT NULL,
  `signal_strength` varchar(10) NOT NULL,
  `alert_type` varchar(30) NOT NULL,
  `market_id` varchar(200) NOT NULL,
  `market_title` varchar(500) NOT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_pal_notified` (`notified_at`),
  KEY `idx_pal_market` (`market_id`,`notified_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `polymarket_historical_odds` (
  `btc_change_1h` decimal(8,4) DEFAULT NULL,
  `btc_change_24h` decimal(8,4) DEFAULT NULL,
  `btc_change_4h` decimal(8,4) DEFAULT NULL,
  `btc_price` decimal(12,2) DEFAULT NULL,
  `prob` decimal(5,4) NOT NULL,
  `prob_delta_1h` decimal(5,4) DEFAULT NULL,
  `event_time` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `market_category` varchar(50) DEFAULT NULL,
  `market_id` varchar(200) NOT NULL,
  `token_id` varchar(200) DEFAULT NULL,
  `market_title` varchar(500) NOT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `uk_pho_market_event` (`market_id`,`event_time`),
  KEY `idx_pho_event_time` (`event_time`),
  KEY `idx_pho_delta` (`prob_delta_1h`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `polymarket_odds_snapshot` (
  `btc_price` decimal(12,2) DEFAULT NULL,
  `is_resolved` bit(1) NOT NULL,
  `largest_single_bet_usdc` decimal(18,2) DEFAULT NULL,
  `prob` decimal(5,4) NOT NULL,
  `prob_1h_ago` decimal(5,4) DEFAULT NULL,
  `prob_delta_1h` decimal(5,4) DEFAULT NULL,
  `rolling_avg_volume_15m` decimal(18,2) DEFAULT NULL,
  `volume_delta_15m` decimal(18,2) DEFAULT NULL,
  `volume_spike_ratio` decimal(8,2) DEFAULT NULL,
  `volume_total` decimal(18,2) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `snapshotted_at` datetime(6) NOT NULL,
  `relevance_tag` varchar(10) NOT NULL,
  `market_id` varchar(200) NOT NULL,
  `market_title` varchar(500) NOT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_pos_market_time` (`market_id`,`snapshotted_at`),
  KEY `idx_pos_snapshotted` (`snapshotted_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `position_annotation` (
  `created_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `live_signal_id` bigint NOT NULL,
  `tag` varchar(32) DEFAULT NULL,
  `created_by` varchar(64) NOT NULL,
  `note` text NOT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_pa_live` (`live_signal_id`),
  KEY `idx_pa_tag` (`tag`,`created_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `server_startup_log` (
  `first_eval_at` datetime(6) DEFAULT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `started_at` datetime(6) NOT NULL,
  `ws_ready_at` datetime(6) DEFAULT NULL,
  `note` varchar(500) DEFAULT NULL,
  PRIMARY KEY (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `signal_outcome_verification` (
  `entry_price` decimal(20,8) NOT NULL,
  `last_price` decimal(20,8) DEFAULT NULL,
  `sl_price` decimal(20,8) DEFAULT NULL,
  `tp_price` decimal(20,8) DEFAULT NULL,
  `created_at` datetime(6) NOT NULL,
  `finalized_at` datetime(6) DEFAULT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `last_checked_at` datetime(6) DEFAULT NULL,
  `live_signal_id` bigint NOT NULL,
  `interval_code` varchar(10) NOT NULL,
  `side` varchar(10) NOT NULL,
  `outcome` varchar(16) NOT NULL,
  `decision` varchar(20) NOT NULL,
  `symbol` varchar(20) NOT NULL,
  `decision_layer` varchar(64) NOT NULL,
  PRIMARY KEY (`id`),
  UNIQUE KEY `UKovg7i30qni5r9ho0ognqqm107` (`live_signal_id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `strategy_override` (
  `created_at` datetime(6) NOT NULL,
  `expires_at` datetime(6) NOT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `revoked_at` datetime(6) DEFAULT NULL,
  `strategy_id` bigint NOT NULL,
  `interval_code` varchar(10) DEFAULT NULL,
  `action` varchar(16) NOT NULL,
  `symbol` varchar(20) DEFAULT NULL,
  `created_by` varchar(64) NOT NULL,
  `reason` varchar(500) NOT NULL,
  `config_patch` json DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `idx_ov_active` (`strategy_id`,`expires_at`,`revoked_at`),
  KEY `idx_ov_symbol` (`symbol`,`expires_at`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40101 SET @saved_cs_client     = @@character_set_client */;
/*!50503 SET character_set_client = utf8mb4 */;
CREATE TABLE `tg_notification_log` (
  `use_html` bit(1) DEFAULT NULL,
  `id` bigint NOT NULL AUTO_INCREMENT,
  `rule_id` bigint DEFAULT NULL,
  `sent_at` datetime(6) NOT NULL,
  `level` varchar(20) DEFAULT NULL,
  `symbol` varchar(20) DEFAULT NULL,
  `source` varchar(100) DEFAULT NULL,
  `message` text NOT NULL,
  PRIMARY KEY (`id`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci;
/*!40101 SET character_set_client = @saved_cs_client */;
/*!40103 SET TIME_ZONE=@OLD_TIME_ZONE */;

/*!40101 SET SQL_MODE=@OLD_SQL_MODE */;
/*!40014 SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS */;
/*!40014 SET UNIQUE_CHECKS=@OLD_UNIQUE_CHECKS */;
/*!40101 SET CHARACTER_SET_CLIENT=@OLD_CHARACTER_SET_CLIENT */;
/*!40101 SET CHARACTER_SET_RESULTS=@OLD_CHARACTER_SET_RESULTS */;
/*!40101 SET COLLATION_CONNECTION=@OLD_COLLATION_CONNECTION */;
/*!40111 SET SQL_NOTES=@OLD_SQL_NOTES */;

