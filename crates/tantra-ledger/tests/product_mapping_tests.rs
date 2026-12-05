//! Journal contract-note `ProductType` is a charge-segment view over core `Product` (gap 0014).

use tantra_ledger::journal::ProductType;
use tantra_ledger::portfolio::Product;

#[test]
fn product_reexport_is_core_type() {
    let p: tantra_core::Product = Product::Delivery;
    assert!(p.requires_settlement());
}

#[test]
fn journal_view_maps_equity_products() {
    assert_eq!(
        ProductType::try_from(Product::Delivery),
        Ok(ProductType::Delivery)
    );
    assert_eq!(
        ProductType::try_from(Product::Mtf),
        Ok(ProductType::Delivery)
    );
    for p in [
        Product::Intraday,
        Product::CoverOrder,
        Product::BracketOrder,
    ] {
        assert_eq!(ProductType::try_from(p), Ok(ProductType::Intraday));
    }
}

#[test]
fn normal_carry_has_no_lossless_segment() {
    assert!(ProductType::try_from(Product::Normal).is_err());
}
