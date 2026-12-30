//! FIFO realized lots with per-lot charges, 12-month term classification and
//! Indian financial-year (April to March) summaries. Pure and deterministic.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use chrono::{Datelike, Months, NaiveDate};
use rust_decimal::{Decimal, RoundingStrategy};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tantra_core::{InstrumentId, OrderSide};

/// Errors from capital-gains realization.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CapitalGainsError {
    /// A price or quantity was zero or negative.
    #[error("{field} must be positive")]
    NonPositive {
        /// Name of the offending field.
        field: &'static str,
    },
    /// Charges were negative.
    #[error("charges must not be negative")]
    NegativeCharges,
    /// A fill is dated earlier than the previous fill.
    #[error("fill dated {date} is out of order")]
    OutOfOrder {
        /// Date of the offending fill.
        date: NaiveDate,
    },
    /// A sell exceeded the open quantity.
    #[error("oversold {instrument} on {date} by {short_by}")]
    Oversold {
        /// Instrument display string.
        instrument: String,
        /// Sell date.
        date: NaiveDate,
        /// Quantity that could not be matched.
        short_by: Decimal,
    },
    /// Calendar arithmetic overflowed.
    #[error("date arithmetic overflow")]
    DateOverflow,
    /// A financial-year label could not be parsed.
    #[error("invalid financial year label: {0}")]
    InvalidFinancialYear(String),
}

/// One delivery trade used for realization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RealizationFill {
    /// Instrument traded.
    pub instrument: InstrumentId,
    /// Buy or sell.
    pub side: OrderSide,
    /// Trade date.
    pub trade_date: NaiveDate,
    /// Unit price (> 0).
    pub price: Decimal,
    /// Quantity (> 0).
    pub quantity: Decimal,
    /// Total fees of this trade (>= 0).
    pub charges: Decimal,
}

/// Holding-period term.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GainTerm {
    /// Held 12 calendar months or less.
    ShortTerm,
    /// Held more than 12 calendar months.
    LongTerm,
}

impl GainTerm {
    /// Classify: long-term iff `sell > buy + 12 calendar months`.
    ///
    /// # Errors
    /// [`CapitalGainsError::DateOverflow`] when the addition overflows.
    pub fn classify(buy: NaiveDate, sell: NaiveDate) -> Result<Self, CapitalGainsError> {
        let limit = buy
            .checked_add_months(Months::new(12))
            .ok_or(CapitalGainsError::DateOverflow)?;
        Ok(if sell > limit {
            Self::LongTerm
        } else {
            Self::ShortTerm
        })
    }
}

/// A buy slice matched against a sell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RealizedLot {
    /// Instrument.
    pub instrument: InstrumentId,
    /// Matched quantity.
    pub quantity: Decimal,
    /// Buy date.
    pub buy_date: NaiveDate,
    /// Sell date.
    pub sell_date: NaiveDate,
    /// Buy unit price.
    pub buy_price: Decimal,
    /// Sell unit price.
    pub sell_price: Decimal,
    /// Buy charges allocated to this slice.
    pub buy_charges: Decimal,
    /// Sell charges allocated to this slice.
    pub sell_charges: Decimal,
    /// `buy_price * quantity + buy_charges`.
    pub cost: Decimal,
    /// `sell_price * quantity - sell_charges`.
    pub proceeds: Decimal,
    /// `proceeds - cost`.
    pub gain: Decimal,
    /// Calendar days held.
    pub holding_days: i64,
    /// Short or long term.
    pub term: GainTerm,
}

/// Remaining open buy lot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpenLot {
    /// Instrument.
    pub instrument: InstrumentId,
    /// Buy date.
    pub buy_date: NaiveDate,
    /// Buy unit price.
    pub buy_price: Decimal,
    /// Remaining quantity.
    pub quantity: Decimal,
    /// Remaining (unallocated) buy charges.
    pub charges: Decimal,
}

fn pro_rata(total: Decimal, part: Decimal, whole: Decimal) -> Decimal {
    (total * part / whole).round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
}

/// FIFO-realize `fills` (caller sorts by date). See [`realize_fifo_with_open`].
///
/// # Errors
/// See [`CapitalGainsError`].
pub fn realize_fifo(fills: &[RealizationFill]) -> Result<Vec<RealizedLot>, CapitalGainsError> {
    realize_fifo_with_open(fills).map(|(lots, _)| lots)
}

/// FIFO-realize `fills`, also returning the still-open lots.
///
/// # Errors
/// See [`CapitalGainsError`].
pub fn realize_fifo_with_open(
    fills: &[RealizationFill],
) -> Result<(Vec<RealizedLot>, Vec<OpenLot>), CapitalGainsError> {
    let mut queues: BTreeMap<String, VecDeque<OpenLot>> = BTreeMap::new();
    let mut out = Vec::new();
    let mut prev: Option<NaiveDate> = None;
    for f in fills {
        if f.price <= Decimal::ZERO {
            return Err(CapitalGainsError::NonPositive { field: "price" });
        }
        if f.quantity <= Decimal::ZERO {
            return Err(CapitalGainsError::NonPositive { field: "quantity" });
        }
        if f.charges < Decimal::ZERO {
            return Err(CapitalGainsError::NegativeCharges);
        }
        if prev.is_some_and(|p| f.trade_date < p) {
            return Err(CapitalGainsError::OutOfOrder { date: f.trade_date });
        }
        prev = Some(f.trade_date);
        let key = f.instrument.to_string();
        let queue = queues.entry(key.clone()).or_default();
        match f.side {
            OrderSide::Buy => queue.push_back(OpenLot {
                instrument: f.instrument.clone(),
                buy_date: f.trade_date,
                buy_price: f.price,
                quantity: f.quantity,
                charges: f.charges,
            }),
            OrderSide::Sell => {
                let mut left = f.quantity;
                let mut sell_charges_left = f.charges;
                while left > Decimal::ZERO {
                    let Some(front) = queue.front_mut() else {
                        return Err(CapitalGainsError::Oversold {
                            instrument: key,
                            date: f.trade_date,
                            short_by: left,
                        });
                    };
                    let take = left.min(front.quantity);
                    let buy_charges = if take == front.quantity {
                        front.charges
                    } else {
                        pro_rata(front.charges, take, front.quantity)
                    };
                    let last = take == left;
                    let sell_charges = if last {
                        sell_charges_left
                    } else {
                        // Pro-rate what is left, so rounding can never drive the last slice negative.
                        pro_rata(sell_charges_left, take, left)
                    };
                    let cost = front.buy_price * take + buy_charges;
                    let proceeds = f.price * take - sell_charges;
                    out.push(RealizedLot {
                        instrument: f.instrument.clone(),
                        quantity: take,
                        buy_date: front.buy_date,
                        sell_date: f.trade_date,
                        buy_price: front.buy_price,
                        sell_price: f.price,
                        buy_charges,
                        sell_charges,
                        cost,
                        proceeds,
                        gain: proceeds - cost,
                        holding_days: (f.trade_date - front.buy_date).num_days(),
                        term: GainTerm::classify(front.buy_date, f.trade_date)?,
                    });
                    sell_charges_left -= sell_charges;
                    left -= take;
                    front.quantity -= take;
                    front.charges -= buy_charges;
                    if front.quantity.is_zero() {
                        queue.pop_front();
                    }
                }
            }
        }
    }
    let open = queues.into_values().flatten().collect();
    Ok((out, open))
}

/// Indian financial year (1 April to 31 March), identified by its start year.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct IndianFinancialYear {
    /// Calendar year in which the FY starts (April).
    pub start_year: i32,
}

impl IndianFinancialYear {
    /// FY containing `date`.
    #[must_use]
    pub fn containing(date: NaiveDate) -> Self {
        let y = date.year();
        Self {
            start_year: if date.month() >= 4 { y } else { y - 1 },
        }
    }

    /// First day (1 April), or `None` if out of calendar range.
    #[must_use]
    pub fn start(&self) -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(self.start_year, 4, 1)
    }

    /// Last day (31 March), or `None` if out of calendar range.
    #[must_use]
    pub fn end(&self) -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(self.start_year.checked_add(1)?, 3, 31)
    }

    /// Label like `2026-27`.
    #[must_use]
    pub fn label(&self) -> String {
        format!(
            "{}-{:02}",
            self.start_year,
            (self.start_year.rem_euclid(100) + 1) % 100
        )
    }

    /// Parse `2026-27`.
    ///
    /// # Errors
    /// [`CapitalGainsError::InvalidFinancialYear`] on malformed input.
    pub fn parse(s: &str) -> Result<Self, CapitalGainsError> {
        let bad = || CapitalGainsError::InvalidFinancialYear(s.to_owned());
        let (a, b) = s.split_once('-').ok_or_else(bad)?;
        let digits = |p: &str| p.bytes().all(|c| c.is_ascii_digit());
        if a.len() != 4 || b.len() != 2 || !digits(a) || !digits(b) || a.starts_with('0') {
            return Err(bad());
        }
        let start_year: i32 = a.parse().map_err(|_| bad())?;
        let second: i32 = b.parse().map_err(|_| bad())?;
        if second != (start_year.rem_euclid(100) + 1) % 100 {
            return Err(bad());
        }
        Ok(Self { start_year })
    }
}

impl fmt::Display for IndianFinancialYear {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FY {}", self.label())
    }
}

/// Realized gains for one financial year.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FinancialYearGains {
    /// The financial year (by sell date).
    pub year: IndianFinancialYear,
    /// Net short-term gain.
    pub short_term_gain: Decimal,
    /// Net long-term gain.
    pub long_term_gain: Decimal,
    /// Sum of both.
    pub total_gain: Decimal,
    /// Total proceeds.
    pub proceeds: Decimal,
    /// Total cost.
    pub cost: Decimal,
    /// Total buy + sell charges.
    pub charges: Decimal,
    /// Number of realized slices.
    pub lot_count: usize,
}

/// Group realized lots by the sell date's financial year, ascending.
#[must_use]
pub fn summarize_by_financial_year(lots: &[RealizedLot]) -> Vec<FinancialYearGains> {
    let mut map: BTreeMap<IndianFinancialYear, FinancialYearGains> = BTreeMap::new();
    for l in lots {
        let year = IndianFinancialYear::containing(l.sell_date);
        let e = map.entry(year).or_insert(FinancialYearGains {
            year,
            short_term_gain: Decimal::ZERO,
            long_term_gain: Decimal::ZERO,
            total_gain: Decimal::ZERO,
            proceeds: Decimal::ZERO,
            cost: Decimal::ZERO,
            charges: Decimal::ZERO,
            lot_count: 0,
        });
        match l.term {
            GainTerm::ShortTerm => e.short_term_gain += l.gain,
            GainTerm::LongTerm => e.long_term_gain += l.gain,
        }
        e.total_gain += l.gain;
        e.proceeds += l.proceeds;
        e.cost += l.cost;
        e.charges += l.buy_charges + l.sell_charges;
        e.lot_count += 1;
    }
    map.into_values().collect()
}
