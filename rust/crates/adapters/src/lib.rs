//! IO of the trading service that only reads: the shared database, OKX account and market
//! endpoints, and exchange kline streams. Nothing here places, changes or cancels an order
//! or writes a row.

pub mod db;
pub mod market;
pub mod okx;
