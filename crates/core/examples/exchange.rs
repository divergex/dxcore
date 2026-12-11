//! A two-participant session on the threaded `Exchange`. Quoted in the guide at
//! `docs/exchange.mdx`; keep the `ANCHOR` markers in sync with it.

use std::time::Duration;

use dxcore::core::Instrument;
use dxcore::trading::{Exchange, ExchangeEvent, Liquidity, MarketEvent, OrderKind, Side};

const WAIT: Duration = Duration::from_secs(5);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // ANCHOR: register
    let exchange = Exchange::new();
    exchange.register(
        Instrument {
            contract_id: 1,
            symbol: "AAPL".into(),
            security_type: "STK".into(),
            exchange: "SIM".into(),
            currency: "USD".into(),
        },
        0.01, // tick size
    )?;

    // Subscribe before trading: a market feed only carries what happens
    // after it was created.
    let mut tape = exchange.market("AAPL")?;
    // ANCHOR_END: register

    // ANCHOR: connect
    let (maker, maker_events) = exchange.connect()?;
    let (taker, taker_events) = exchange.connect()?;
    // ANCHOR_END: connect

    // ANCHOR: rest
    let sell = maker.submit("AAPL", Side::Sell, OrderKind::Limit(150.0), 10.0)?;

    assert_eq!(
        maker_events.recv_timeout(WAIT)?,
        ExchangeEvent::Accepted {
            symbol: "AAPL".into(),
            id: sell,
            remaining: 10.0,
            rested: true,
        }
    );
    // ANCHOR_END: rest

    // ANCHOR: cross
    let buy = taker.submit("AAPL", Side::Buy, OrderKind::Market, 4.0)?;

    // The taker hears Accepted, then a Fill with Liquidity::Taker.
    assert!(matches!(
        taker_events.recv_timeout(WAIT)?,
        ExchangeEvent::Accepted { rested: false, .. }
    ));
    assert_eq!(
        taker_events.recv_timeout(WAIT)?,
        ExchangeEvent::Fill {
            symbol: "AAPL".into(),
            id: buy,
            price: 150.0,
            quantity: 4.0,
            liquidity: Liquidity::Taker,
        }
    );

    // The maker's own resting order was filled; only the maker is told.
    assert!(matches!(
        maker_events.recv_timeout(WAIT)?,
        ExchangeEvent::Fill { liquidity: Liquidity::Maker, quantity, .. } if quantity == 4.0
    ));
    // ANCHOR_END: cross

    // ANCHOR: cancel
    maker.cancel("AAPL", sell)?;
    assert_eq!(
        maker_events.recv_timeout(WAIT)?,
        ExchangeEvent::Cancelled {
            symbol: "AAPL".into(),
            id: sell,
            quantity: 6.0, // 10 resting minus the 4 that traded
        }
    );
    // ANCHOR_END: cancel

    // ANCHOR: market_data
    // Events arrive in the order the matcher produced them: the ask appeared,
    // the trade printed, then the ask went away with the cancel.
    let mut trades = 0;
    while let Ok(event) = tape.recv_timeout(WAIT) {
        match event {
            MarketEvent::Top { bid: None, ask: None, .. } => break,
            MarketEvent::Trade { price, quantity, .. } => {
                assert_eq!((price, quantity), (150.0, 4.0));
                trades += 1;
            }
            MarketEvent::Top { .. } => {}
        }
    }
    assert_eq!(trades, 1);

    let data = exchange.snapshot("AAPL")?;
    assert_eq!(data.last, Some(150.0));
    assert_eq!(data.volume, 4.0);
    assert_eq!(data.trades, 1);
    // ANCHOR_END: market_data

    Ok(())
}
