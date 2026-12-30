use chrono::NaiveDate;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use tantra_core::{Exchange, InstrumentId, OrderSide};
use tantra_ledger::capital_gains::{
    CapitalGainsError, GainTerm, IndianFinancialYear, RealizationFill, realize_fifo,
    summarize_by_financial_year,
};

fn id(s: &str) -> InstrumentId {
    InstrumentId::try_new(Exchange::Nse, s).unwrap()
}
fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}
fn fill(
    s: &str,
    side: OrderSide,
    date: NaiveDate,
    price: Decimal,
    qty: Decimal,
    charges: Decimal,
) -> RealizationFill {
    RealizationFill {
        instrument: id(s),
        side,
        trade_date: date,
        price,
        quantity: qty,
        charges,
    }
}

#[test]
fn partial_sell_across_two_lots() {
    let fills = vec![
        fill(
            "AAA",
            OrderSide::Buy,
            d(2024, 1, 10),
            dec!(100),
            dec!(10),
            dec!(10),
        ),
        fill(
            "AAA",
            OrderSide::Buy,
            d(2024, 6, 10),
            dec!(110),
            dec!(10),
            dec!(5),
        ),
        fill(
            "AAA",
            OrderSide::Sell,
            d(2024, 9, 10),
            dec!(120),
            dec!(15),
            dec!(7),
        ),
    ];
    let lots = realize_fifo(&fills).unwrap();
    assert_eq!(lots.len(), 2);
    // slice 1: whole first lot; sell charges 7*10/15 = 4.67
    assert_eq!(lots[0].quantity, dec!(10));
    assert_eq!(lots[0].buy_charges, dec!(10));
    assert_eq!(lots[0].sell_charges, dec!(4.67));
    assert_eq!(lots[0].cost, dec!(1010));
    assert_eq!(lots[0].proceeds, dec!(1195.33));
    assert_eq!(lots[0].gain, dec!(185.33));
    // slice 2: 5 of second lot; buy charges 2.50; sell remainder 2.33
    assert_eq!(lots[1].quantity, dec!(5));
    assert_eq!(lots[1].buy_charges, dec!(2.50));
    assert_eq!(lots[1].sell_charges, dec!(2.33));
    assert_eq!(lots[1].cost, dec!(552.50));
    assert_eq!(lots[1].proceeds, dec!(597.67));
    assert_eq!(lots[1].gain, dec!(45.17));
    assert_eq!(lots[0].sell_charges + lots[1].sell_charges, dec!(7));
    assert_eq!(lots[0].holding_days, 244);
    assert_eq!(lots[0].term, GainTerm::ShortTerm);
}

#[test]
fn leap_year_term_boundary() {
    let buy = fill(
        "AAA",
        OrderSide::Buy,
        d(2024, 2, 29),
        dec!(10),
        dec!(1),
        dec!(0),
    );
    let s1 = fill(
        "AAA",
        OrderSide::Sell,
        d(2025, 2, 28),
        dec!(10),
        dec!(1),
        dec!(0),
    );
    let s2 = fill(
        "AAA",
        OrderSide::Sell,
        d(2025, 3, 1),
        dec!(10),
        dec!(1),
        dec!(0),
    );
    let a = realize_fifo(&[buy.clone(), s1]).unwrap();
    assert_eq!(a[0].term, GainTerm::ShortTerm);
    let b = realize_fifo(&[buy, s2]).unwrap();
    assert_eq!(b[0].term, GainTerm::LongTerm);
}

#[test]
fn financial_year_boundaries_and_labels() {
    assert_eq!(
        IndianFinancialYear::containing(d(2026, 3, 31)).start_year,
        2025
    );
    assert_eq!(
        IndianFinancialYear::containing(d(2026, 4, 1)).start_year,
        2026
    );
    let fy = IndianFinancialYear { start_year: 2026 };
    assert_eq!(fy.start(), Some(d(2026, 4, 1)));
    assert_eq!(fy.end(), Some(d(2027, 3, 31)));
    assert_eq!(fy.label(), "2026-27");
    assert_eq!(fy.to_string(), "FY 2026-27");
    assert_eq!(IndianFinancialYear::parse("2026-27").unwrap(), fy);
    assert_eq!(IndianFinancialYear { start_year: 1999 }.label(), "1999-00");
    assert_eq!(
        IndianFinancialYear::parse("1999-00").unwrap().start_year,
        1999
    );
    assert!(IndianFinancialYear::parse("2026-28").is_err());
    assert!(IndianFinancialYear::parse("2026").is_err());
}

#[test]
fn oversold_errors() {
    let fills = vec![
        fill(
            "AAA",
            OrderSide::Buy,
            d(2024, 1, 1),
            dec!(10),
            dec!(5),
            dec!(0),
        ),
        fill(
            "AAA",
            OrderSide::Sell,
            d(2024, 2, 1),
            dec!(10),
            dec!(8),
            dec!(0),
        ),
    ];
    match realize_fifo(&fills) {
        Err(CapitalGainsError::Oversold { short_by, .. }) => assert_eq!(short_by, dec!(3)),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn out_of_order_errors() {
    let fills = vec![
        fill(
            "AAA",
            OrderSide::Buy,
            d(2024, 2, 1),
            dec!(10),
            dec!(5),
            dec!(0),
        ),
        fill(
            "AAA",
            OrderSide::Sell,
            d(2024, 1, 1),
            dec!(10),
            dec!(1),
            dec!(0),
        ),
    ];
    assert_eq!(
        realize_fifo(&fills),
        Err(CapitalGainsError::OutOfOrder {
            date: d(2024, 1, 1)
        })
    );
}

#[test]
fn instruments_are_separate() {
    let fills = vec![
        fill(
            "AAA",
            OrderSide::Buy,
            d(2024, 1, 1),
            dec!(10),
            dec!(5),
            dec!(0),
        ),
        fill(
            "BBB",
            OrderSide::Buy,
            d(2024, 1, 2),
            dec!(20),
            dec!(5),
            dec!(0),
        ),
        fill(
            "BBB",
            OrderSide::Sell,
            d(2024, 2, 1),
            dec!(30),
            dec!(5),
            dec!(0),
        ),
    ];
    let lots = realize_fifo(&fills).unwrap();
    assert_eq!(lots.len(), 1);
    assert_eq!(lots[0].instrument, id("BBB"));
    assert_eq!(lots[0].gain, dec!(50));
    let over = vec![
        fill(
            "AAA",
            OrderSide::Buy,
            d(2024, 1, 1),
            dec!(10),
            dec!(5),
            dec!(0),
        ),
        fill(
            "BBB",
            OrderSide::Sell,
            d(2024, 2, 1),
            dec!(30),
            dec!(1),
            dec!(0),
        ),
    ];
    assert!(matches!(
        realize_fifo(&over),
        Err(CapitalGainsError::Oversold { .. })
    ));
}

#[test]
fn summary_groups_by_sell_fy() {
    let fills = vec![
        fill(
            "AAA",
            OrderSide::Buy,
            d(2023, 1, 1),
            dec!(100),
            dec!(10),
            dec!(2),
        ),
        fill(
            "AAA",
            OrderSide::Sell,
            d(2024, 3, 31),
            dec!(110),
            dec!(4),
            dec!(1),
        ),
        fill(
            "AAA",
            OrderSide::Sell,
            d(2024, 4, 1),
            dec!(120),
            dec!(6),
            dec!(1),
        ),
    ];
    let lots = realize_fifo(&fills).unwrap();
    let s = summarize_by_financial_year(&lots);
    assert_eq!(s.len(), 2);
    assert_eq!(s[0].year.start_year, 2023);
    assert_eq!(s[1].year.start_year, 2024);
    assert_eq!(s[0].lot_count, 1);
    assert_eq!(s[0].long_term_gain, s[0].total_gain);
    assert_eq!(s[0].short_term_gain, dec!(0));
    // FY23-24: cost 400+0.80, proceeds 440-1
    assert_eq!(s[0].cost, dec!(400.80));
    assert_eq!(s[0].proceeds, dec!(439));
    assert_eq!(s[0].total_gain, dec!(38.20));
    assert_eq!(s[0].charges, dec!(1.80));
    assert_eq!(
        s[1].total_gain,
        dec!(720) - dec!(1) - dec!(600) - dec!(1.20)
    );
}

#[test]
fn sell_charges_never_go_negative_across_many_lots() {
    // Four one-share lots sold together with 0.02 of charges: pro-rating the original charge
    // each time would give 0.01, 0.01, 0.01, -0.01.
    let mut fills: Vec<RealizationFill> = (1..=4)
        .map(|day| {
            fill(
                "AAA",
                OrderSide::Buy,
                d(2025, 1, day),
                dec!(100),
                dec!(1),
                dec!(0),
            )
        })
        .collect();
    fills.push(fill(
        "AAA",
        OrderSide::Sell,
        d(2025, 2, 1),
        dec!(110),
        dec!(4),
        dec!(0.02),
    ));
    let lots = realize_fifo(&fills).unwrap();
    assert_eq!(lots.len(), 4);
    assert!(
        lots.iter().all(|l| l.sell_charges >= Decimal::ZERO),
        "{lots:?}"
    );
    assert_eq!(
        lots.iter().map(|l| l.sell_charges).sum::<Decimal>(),
        dec!(0.02)
    );
}

#[test]
fn financial_year_parse_rejects_signs_and_leading_zeros() {
    for bad in ["2006-+7", "+206-07", "0026-27", "2026-2a"] {
        assert!(IndianFinancialYear::parse(bad).is_err(), "{bad}");
    }
    assert_eq!(
        IndianFinancialYear::parse("2099-00").unwrap().start_year,
        2099
    );
    let edge = IndianFinancialYear {
        start_year: i32::MAX,
    };
    assert_eq!(edge.end(), None);
    assert_eq!(
        edge.label(),
        format!("{}-{:02}", i32::MAX, (i32::MAX % 100 + 1) % 100)
    );
}
