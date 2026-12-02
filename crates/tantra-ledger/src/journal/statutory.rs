//! Exact-`Decimal` statutory rates for MCX and CDS derivatives, plus the SEBI
//! turnover fee shared by every segment.
//!
//! Rates were cross-checked against the Zerodha charges page on 2026-11-30;
//! this module closes tantra-market gap 0018. CDS (currency) derivatives carry
//! no STT or CTT, so there is no CDS transaction-tax rate here.

use rust_decimal::Decimal;

/// Commodities Transaction Tax on the sell side of MCX commodity futures: 0.01%
/// of turnover.
///
/// Source: Finance Act 2013, Chapter VII; applies to non-agricultural
/// commodity futures. Agricultural futures are exempt but are priced as
/// non-agri here (see `tantra-market/docs/gaps/0019-mcx-agri-commodity-fee-class.md`).
/// Unchanged by Finance Act 2026.
pub fn mcx_ctt_futures_sell_rate() -> Decimal {
    Decimal::new(1, 4)
}

/// Commodities Transaction Tax on the sell side of MCX commodity options: 0.05%
/// of premium.
///
/// Source: Finance Act 2013, Chapter VII.
pub fn mcx_ctt_options_sell_rate() -> Decimal {
    Decimal::new(5, 4)
}

/// Stamp duty on the buy side of MCX commodity futures: 0.002% of turnover.
///
/// Source: Indian Stamp Act 1899 as amended by Finance Act 2019, effective
/// 2020-07-01; buy side only.
pub fn mcx_stamp_futures_buy_rate() -> Decimal {
    Decimal::new(2, 5)
}

/// Stamp duty on the buy side of MCX commodity options: 0.003% of premium.
///
/// Source: Indian Stamp Act 1899 as amended by Finance Act 2019, effective
/// 2020-07-01; buy side only.
pub fn mcx_stamp_options_buy_rate() -> Decimal {
    Decimal::new(3, 5)
}

/// Stamp duty on the buy side of CDS currency futures and options: 0.0001% of
/// turnover.
///
/// Source: Indian Stamp Act 1899 as amended by Finance Act 2019, effective
/// 2020-07-01; buy side only.
pub fn cds_stamp_buy_rate() -> Decimal {
    Decimal::new(1, 6)
}

/// SEBI turnover fee: INR 10 per crore (0.0001%) of turnover, all segments.
///
/// MCX agricultural contracts pay INR 1 per crore instead (see
/// `tantra-market/docs/gaps/0019-mcx-agri-commodity-fee-class.md`).
pub fn sebi_turnover_fee_rate() -> Decimal {
    Decimal::new(1, 6)
}
