#[cfg(feature = "integration")]
mod integration {
    use dxcore::core::Instrument;
    use dxcore::interface::external::robobanker::RobobankerInterface;
    use dxcore::interface::{MarketInterface, Span};
    use jiff::ToSpan;
    use polars::prelude::DataType;

    fn instrument(symbol: &str) -> Instrument {
        Instrument {
            contract_id: 0,
            symbol: symbol.to_string(),
            security_type: "STK".into(),
            exchange: "SMART".into(),
            currency: "BRL".into(),
        }
    }

    fn asset() -> String {
        std::env::var("ROBOBANKER_ASSET").expect("ROBOBANKER_ASSET is not set")
    }

    #[test]
    fn daily_history_returns_bars() {
        let interface = RobobankerInterface::from_env().expect("ROBOBANKER_URL/JWT not set");
        let bar_size: Span = 1.days();
        let frame = interface
            .market_history(&instrument(&asset()), bar_size, 30.days())
            .expect("market_history failed");

        assert!(!frame.is_empty(), "no bars returned");
        assert_eq!(frame.get_column_names()[0], "date");
        assert_eq!(frame.column("date").unwrap().dtype(), &DataType::Date);

        let close = frame.column("close").unwrap().f64().unwrap();
        assert!(close.into_iter().flatten().all(f64::is_finite));
    }

    #[test]
    fn unknown_asset_is_rejected() {
        let interface = RobobankerInterface::from_env().expect("ROBOBANKER_URL/JWT not set");
        let result = interface.market_history(&instrument("NOT_A_REAL_ASSET"), 1.days(), 30.days());
        assert!(result.is_err(), "unexpected success: {result:?}");
    }

    #[test]
    fn a_bad_token_is_rejected() {
        let base = std::env::var("ROBOBANKER_URL").expect("ROBOBANKER_URL is not set");
        let interface = RobobankerInterface::new(base, "not-a-jwt").unwrap();
        let result = interface.market_history(&instrument(&asset()), 1.days(), 30.days());
        assert!(result.is_err(), "unexpected success: {result:?}");
    }
}
