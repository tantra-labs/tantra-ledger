//! Order specification carried on tracked entries and the amend delta applied
//! by a full replace (plan 0008 Phase 1, gap 0032 items 1 and 3).

use serde::{Deserialize, Serialize};
use tantra_core::{
    AccountId, AlgoId, InstrumentId, ModifyRequest, OrderRequest, OrderSide, OrderType,
    OrderVariety, Price, Product, Quantity, TimeInForce,
};

use super::OrderError;

/// Venue-facing shape of an order as submitted (everything but the quantity,
/// which lives on the entry). `None` on an entry only for legacy restored
/// orders that predate the spec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderSpec {
    /// Traded instrument.
    pub instrument: InstrumentId,
    /// Order side.
    pub side: OrderSide,
    /// Margin / delivery product.
    pub product: Product,
    /// Order variety (regular, AMO, cover, ...).
    pub variety: OrderVariety,
    /// Order type with its price / trigger components.
    pub order_type: OrderType,
    /// Time in force.
    pub tif: TimeInForce,
    /// Disclosed (iceberg-visible) quantity, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disclosed_qty: Option<Quantity>,
    /// SEBI algo id of the submitting strategy.
    pub algo_id: AlgoId,
    /// Account the order belongs to (from the request `client_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AccountId>,
}

impl From<&OrderRequest> for OrderSpec {
    fn from(r: &OrderRequest) -> Self {
        Self {
            instrument: r.instrument.clone(),
            side: r.side,
            product: r.product,
            variety: r.variety,
            order_type: r.order_type,
            tif: r.tif,
            disclosed_qty: r.disclosed_quantity,
            algo_id: r.algo_id.clone(),
            account: r.client_id.as_deref().map(AccountId::new),
        }
    }
}

impl OrderSpec {
    /// The spec after applying `delta`'s non-quantity fields.
    ///
    /// Price / trigger fields must fit the effective order type: a new price
    /// needs a limit component, a new trigger a stop component, and a market
    /// order takes neither.
    ///
    /// # Errors
    /// [`OrderError::InvalidParameters`] when a price or trigger does not fit
    /// the effective order type.
    pub fn with_delta(&self, delta: &ReplaceDelta) -> Result<Self, OrderError> {
        let base = delta.new_order_type.unwrap_or(self.order_type);
        let (p, t) = (delta.new_price, delta.new_trigger_price);
        let order_type = match base {
            OrderType::Market if p.is_none() && t.is_none() => OrderType::Market,
            OrderType::Limit(old) if t.is_none() => OrderType::Limit(p.unwrap_or(old)),
            OrderType::StopLoss(old) if p.is_none() => OrderType::StopLoss(t.unwrap_or(old)),
            OrderType::StopLimit { trigger, limit } => OrderType::StopLimit {
                trigger: t.unwrap_or(trigger),
                limit: p.unwrap_or(limit),
            },
            _ => return Err(OrderError::InvalidParameters),
        };
        let mut next = self.clone();
        next.order_type = order_type;
        if let Some(tif) = delta.new_tif {
            next.tif = tif;
        }
        if let Some(d) = delta.new_disclosed_qty {
            next.disclosed_qty = Some(d);
        }
        Ok(next)
    }
}

/// The fields a full replace (amend) changes; every field is optional and
/// `None` leaves the corresponding order attribute unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaceDelta {
    /// New total order quantity (must exceed the filled quantity).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_quantity: Option<Quantity>,
    /// New limit price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_price: Option<Price>,
    /// New trigger price.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_trigger_price: Option<Price>,
    /// New order type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_order_type: Option<OrderType>,
    /// New disclosed quantity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_disclosed_qty: Option<Quantity>,
    /// New time in force.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_tif: Option<TimeInForce>,
}

impl ReplaceDelta {
    /// A delta that only changes the quantity.
    #[must_use]
    pub fn quantity(new_quantity: Quantity) -> Self {
        Self {
            new_quantity: Some(new_quantity),
            ..Self::default()
        }
    }

    /// True when the delta changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl From<&ModifyRequest> for ReplaceDelta {
    fn from(m: &ModifyRequest) -> Self {
        Self {
            new_quantity: m.new_qty,
            new_price: m.new_price,
            new_trigger_price: m.new_trigger_price,
            new_order_type: m.new_order_type,
            new_disclosed_qty: m.new_disclosed_qty,
            new_tif: m.new_tif,
        }
    }
}
