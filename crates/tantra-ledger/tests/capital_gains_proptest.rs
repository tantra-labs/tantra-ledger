use chrono::NaiveDate;
use proptest::prelude::*;
use rust_decimal::Decimal;
use tantra_core::{Exchange, InstrumentId, OrderSide};
use tantra_ledger::capital_gains::{RealizationFill, realize_fifo_with_open};

proptest! {
    #[test]
    fn charges_and_quantity_conserved(
        ops in proptest::collection::vec((any::<bool>(), 1u32..50, 1u32..500, 0u32..2000, 0u32..3), 1..30)
    ) {
        let inst = InstrumentId::try_new(Exchange::Nse, "AAA").unwrap();
        let mut date = NaiveDate::from_ymd_opt(2023, 1, 1).unwrap();
        let mut held = Decimal::ZERO;
        let mut fills = Vec::new();
        let (mut sold, mut buy_ch, mut sell_ch) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
        for (is_buy, qty, price, ch, gap) in ops {
            date += chrono::Duration::days(i64::from(gap) * 100);
            let q = Decimal::from(qty);
            let charges = Decimal::new(i64::from(ch), 2);
            if is_buy || held < q {
                held += q;
                buy_ch += charges;
                fills.push(RealizationFill { instrument: inst.clone(), side: OrderSide::Buy,
                    trade_date: date, price: Decimal::from(price), quantity: q, charges });
            } else {
                held -= q;
                sold += q;
                sell_ch += charges;
                fills.push(RealizationFill { instrument: inst.clone(), side: OrderSide::Sell,
                    trade_date: date, price: Decimal::from(price), quantity: q, charges });
            }
        }
        let (lots, open) = realize_fifo_with_open(&fills).unwrap();
        for l in &lots {
            prop_assert!(l.buy_charges >= Decimal::ZERO && l.sell_charges >= Decimal::ZERO, "{:?}", l);
            prop_assert_eq!(l.cost, l.buy_price * l.quantity + l.buy_charges);
            prop_assert_eq!(l.proceeds, l.sell_price * l.quantity - l.sell_charges);
            prop_assert_eq!(l.gain, l.proceeds - l.cost);
        }
        prop_assert_eq!(lots.iter().map(|l| l.quantity).sum::<Decimal>(), sold);
        let open_ch: Decimal = open.iter().map(|o| o.charges).sum();
        prop_assert_eq!(lots.iter().map(|l| l.buy_charges).sum::<Decimal>() + open_ch, buy_ch);
        prop_assert_eq!(lots.iter().map(|l| l.sell_charges).sum::<Decimal>(), sell_ch);
        prop_assert_eq!(open.iter().map(|o| o.quantity).sum::<Decimal>(), held);
    }
}
