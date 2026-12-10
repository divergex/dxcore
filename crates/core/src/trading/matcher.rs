use std::thread::{self, JoinHandle};

use crate::Error;
use crate::queue::{self, Multi, Publisher, Receiver, Sender, Single, Subscriber};
use crate::trading::{BookOrder, OrderBook, OrderBookError, OrderId, Price, Trade};

#[derive(Debug, Clone, PartialEq)]
pub enum MatcherCommand {
    Submit(BookOrder),
    Cancel(OrderId),
}

#[derive(Debug, Clone, PartialEq)]
pub enum MatcherReport {
    Accepted {
        id: OrderId,
        remaining: f64,
        rested: bool,
    },
    Trade(Trade),
    Cancelled {
        id: OrderId,
        quantity: f64,
    },
    Rejected {
        id: OrderId,
        reason: String,
    },
    Top {
        bid: Option<Price>,
        ask: Option<Price>,
    },
}

pub struct Matcher {
    book: OrderBook,
    orders: Receiver<MatcherCommand>,
    reports: Publisher<MatcherReport, Single>,
    top: (Option<Price>, Option<Price>),
}

impl Matcher {
    pub fn new(
        tick_size: i64,
        orders: Receiver<MatcherCommand>,
        reports: Publisher<MatcherReport, Single>,
    ) -> Result<Self, OrderBookError> {
        Ok(Self {
            book: OrderBook::new(tick_size)?,
            orders,
            reports,
            top: (None, None),
        })
    }

    pub fn book(&self) -> &OrderBook {
        &self.book
    }

    pub fn apply(&mut self, command: MatcherCommand) {
        match command {
            MatcherCommand::Submit(order) => {
                let id = order.id;
                match self.book.submit(order) {
                    Ok(fill) => {
                        self.reports.publish(MatcherReport::Accepted {
                            id,
                            remaining: fill.remaining,
                            rested: fill.rested,
                        });
                        for trade in fill.trades {
                            self.reports.publish(MatcherReport::Trade(trade));
                        }
                    }
                    Err(error) => {
                        self.reports.publish(MatcherReport::Rejected {
                            id,
                            reason: error.to_string(),
                        });
                    }
                }
            }
            MatcherCommand::Cancel(id) => match self.book.cancel(id) {
                Some(order) => {
                    self.reports.publish(MatcherReport::Cancelled {
                        id,
                        quantity: order.quantity,
                    });
                }
                None => {
                    self.reports.publish(MatcherReport::Rejected {
                        id,
                        reason: "order is not open".into(),
                    });
                }
            },
        }
        self.publish_top();
    }

    pub fn poll(&mut self, max: usize) -> usize {
        let commands = self.orders.drain(max);
        let applied = commands.len();
        for command in commands {
            self.apply(command);
        }
        applied
    }

    pub fn run(mut self) -> OrderBook {
        while let Ok(command) = self.orders.recv() {
            self.apply(command);
        }
        self.book
    }

    pub fn spawn(
        tick_size: i64,
        order_capacity: usize,
        report_capacity: usize,
    ) -> Result<MatcherHandle, Error> {
        let (orders, command_rx) = queue::mpsc(order_capacity)?;
        let (report_tx, reports) = queue::spmc(report_capacity)?;
        let matcher = Self::new(tick_size, command_rx, report_tx)
            .map_err(|error| Error::Interface(error.to_string()))?;
        let thread = thread::Builder::new()
            .name("matcher".into())
            .spawn(move || matcher.run())
            .map_err(|error| Error::Interface(error.to_string()))?;
        Ok(MatcherHandle {
            orders,
            reports,
            thread,
        })
    }

    fn publish_top(&mut self) {
        let top = (self.book.best_bid(), self.book.best_ask());
        if top != self.top {
            self.top = top;
            self.reports.publish(MatcherReport::Top {
                bid: top.0,
                ask: top.1,
            });
        }
    }
}

pub struct MatcherHandle {
    orders: Sender<MatcherCommand, Multi>,
    reports: Subscriber<MatcherReport>,
    thread: JoinHandle<OrderBook>,
}

impl MatcherHandle {
    pub fn sender(&self) -> Sender<MatcherCommand, Multi> {
        self.orders.clone()
    }

    pub fn subscribe(&self) -> Subscriber<MatcherReport> {
        self.reports.resubscribe()
    }

    pub fn join(self) -> Result<OrderBook, Error> {
        let Self {
            orders,
            reports,
            thread,
        } = self;
        drop(orders);
        drop(reports);
        thread
            .join()
            .map_err(|_| Error::Interface("matcher thread panicked".into()))
    }
}
