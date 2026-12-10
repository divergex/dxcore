use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, ToSpan};
use polars::prelude::*;
use reqwest::blocking::{Client, RequestBuilder};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::Error;
use crate::core::Instrument;
use crate::interface::MarketInterface;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const SECONDS_PER_DAY: i64 = 86_400;

const PRICE_TYPES: [(&str, &str); 6] = [
    ("open", "openprice"),
    ("high", "highprice"),
    ("low", "lowprice"),
    ("close", "closeprice_dminus1"),
    ("adjclose", "adjustprice"),
    ("volume", "volume"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Partner,
    Manager,
}

impl Role {
    fn auth_path(self) -> &'static str {
        match self {
            Role::Partner => "/partner/auth",
            Role::Manager => "/manager/auth",
        }
    }
}

pub struct RobobankerInterface {
    client: Client,
    base_url: String,
    jwt: String,
    assets: Mutex<HashMap<String, String>>,
}

impl RobobankerInterface {
    pub fn new(base_url: impl Into<String>, jwt: impl Into<String>) -> Result<Self, Error> {
        Ok(Self::with_client(
            build_client()?,
            base_url.into(),
            jwt.into(),
        ))
    }

    pub fn from_env() -> Result<Self, Error> {
        let read = |name: &str| {
            std::env::var(name).map_err(|_| Error::Connection(format!("{name} is not set")))
        };
        Self::new(read("ROBOBANKER_URL")?, read("ROBOBANKER_JWT")?)
    }

    pub fn login(
        base_url: impl Into<String>,
        role: Role,
        email: &str,
        password: &str,
        otp: Option<&str>,
    ) -> Result<Self, Error> {
        let client = build_client()?;
        let base_url = base_url.into();
        let base = base_url.trim_end_matches('/');

        let request = client
            .post(format!("{base}{}", role.auth_path()))
            .json(&json!({ "email": email, "password": password }));
        let auth: AuthResponse = parse(&send(request, "login")?, "login")?;

        let jwt = if auth.requires_2fa {
            let code = otp.ok_or_else(|| {
                Error::Interface("this account requires a 2FA code; pass `otp`".into())
            })?;
            let request = client
                .post(format!("{base}/2fa/verify"))
                .bearer_auth(&auth.jwt)
                .json(&json!({ "code": code }));
            parse::<VerifyResponse>(&send(request, "2fa verify")?, "2fa verify")?.jwt
        } else {
            auth.jwt
        };

        Ok(Self::with_client(client, base_url, jwt))
    }

    pub fn with_asset(self, symbol: impl Into<String>, asset_uuid: impl Into<String>) -> Self {
        self.assets().insert(symbol.into(), asset_uuid.into());
        self
    }

    pub fn asset_uuid(&self, symbol: &str) -> Result<String, Error> {
        if let Some(uuid) = self.assets().get(symbol) {
            return Ok(uuid.clone());
        }

        let request = self
            .get("/assets")
            .query(&[("asset_name", symbol), ("rows", "2")]);
        let uuid = pick_asset(symbol, &send(request, "asset lookup")?)?;
        self.assets().insert(symbol.to_owned(), uuid.clone());
        Ok(uuid)
    }

    pub fn price_history(
        &self,
        asset_uuid: &str,
        start: Date,
        end: Date,
    ) -> Result<DataFrame, Error> {
        let price_types = PRICE_TYPES
            .iter()
            .map(|(_, price_type)| *price_type)
            .collect::<Vec<_>>()
            .join(",");
        let request = self
            .get(&format!("/asset/{asset_uuid}/price-history"))
            .query(&[
                ("price_type", price_types.as_str()),
                ("min_date", compact(start).as_str()),
                ("max_date", compact(end).as_str()),
            ]);
        history_frame(&send(request, "price history")?)
    }

    fn with_client(client: Client, base_url: String, jwt: String) -> Self {
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_owned(),
            jwt,
            assets: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.client
            .get(format!("{}{path}", self.base_url))
            .bearer_auth(&self.jwt)
    }

    fn assets(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.assets.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl MarketInterface for RobobankerInterface {
    fn market_history(
        &self,
        contract: &Instrument,
        bar_size: Span,
        duration: Span,
    ) -> PolarsResult<DataFrame> {
        if bar_size.fieldwise() != 1.days() {
            return Err(PolarsError::InvalidOperation(
                format!("robobanker: only daily bars are supported, got {bar_size}").into(),
            ));
        }

        let uuid = self.asset_uuid(&contract.symbol).map_err(polars_error)?;
        // The trait asks for a trailing window ending now; the API takes absolute bounds.
        let end = Timestamp::now().to_zoned(TimeZone::UTC).date();
        let start = end.saturating_sub(duration);

        self.price_history(&uuid, start, end).map_err(polars_error)
    }
}

fn polars_error(error: Error) -> PolarsError {
    PolarsError::ComputeError(format!("robobanker: {error}").into())
}

fn build_client() -> Result<Client, Error> {
    Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| Error::Connection(error.to_string()))
}

fn send(request: RequestBuilder, what: &str) -> Result<String, Error> {
    let response = request
        .send()
        .map_err(|error| Error::Http(format!("{what}: {error}")))?;
    let status = response.status();
    let body = response
        .text()
        .map_err(|error| Error::Http(format!("{what}: {error}")))?;

    if status.is_success() {
        return Ok(body);
    }
    Err(Error::Http(format!(
        "{what}: HTTP {status}: {}",
        api_errors(&body)
    )))
}

fn api_errors(body: &str) -> String {
    #[derive(Deserialize)]
    struct ErrorBody {
        errors: serde_json::Value,
    }

    match serde_json::from_str::<ErrorBody>(body) {
        Ok(parsed) => parsed.errors.to_string(),
        Err(_) => body.chars().take(200).collect(),
    }
}

fn parse<T: DeserializeOwned>(body: &str, what: &str) -> Result<T, Error> {
    serde_json::from_str(body)
        .map_err(|error| Error::Interface(format!("unexpected {what} response: {error}")))
}

#[derive(Deserialize)]
struct AuthResponse {
    jwt: String,
    #[serde(default)]
    requires_2fa: bool,
}

#[derive(Deserialize)]
struct VerifyResponse {
    jwt: String,
}

#[derive(Deserialize)]
struct AssetPage {
    assets: Vec<AssetRow>,
}

#[derive(Deserialize)]
struct AssetRow {
    uuid: String,
}

fn pick_asset(symbol: &str, body: &str) -> Result<String, Error> {
    let page: AssetPage = parse(body, "asset lookup")?;
    match page.assets.as_slice() {
        [asset] => Ok(asset.uuid.clone()),
        [] => Err(Error::Interface(format!(
            "no RoboBanker asset is named {symbol:?}; bind the symbol to an asset uuid with \
             `with_asset`"
        ))),
        _ => Err(Error::Interface(format!(
            "several RoboBanker assets are named {symbol:?}; bind the symbol to an asset uuid \
             with `with_asset`"
        ))),
    }
}

#[derive(Deserialize)]
struct HistoryResponse {
    history: BTreeMap<String, Vec<PricePoint>>,
}

#[derive(Deserialize)]
struct PricePoint {
    price_date: i64,
    value: Option<f64>,
}

fn history_frame(body: &str) -> Result<DataFrame, Error> {
    let response: HistoryResponse = parse(body, "price history")?;

    let mut days = BTreeSet::new();
    let mut series: Vec<BTreeMap<i32, f64>> = Vec::with_capacity(PRICE_TYPES.len());
    for (_, price_type) in PRICE_TYPES {
        let points = response
            .history
            .get(price_type)
            .map(Vec::as_slice)
            .unwrap_or_default();

        // Points arrive newest first, so the first one seen for a day is its latest.
        let mut by_day = BTreeMap::new();
        for point in points {
            let Some(value) = point.value else { continue };
            let day = epoch_day(point.price_date)?;
            days.insert(day);
            by_day.entry(day).or_insert(value);
        }
        series.push(by_day);
    }

    let days: Vec<i32> = days.into_iter().collect();
    let mut columns = vec![
        Column::new("date".into(), &days)
            .cast(&DataType::Date)
            .map_err(|error| Error::Interface(error.to_string()))?,
    ];
    for ((name, _), by_day) in PRICE_TYPES.iter().zip(&series) {
        let values: Vec<Option<f64>> = days.iter().map(|day| by_day.get(day).copied()).collect();
        columns.push(Column::new((*name).into(), &values));
    }

    DataFrame::new(columns).map_err(|error| Error::Interface(error.to_string()))
}

fn epoch_day(price_date: i64) -> Result<i32, Error> {
    let invalid = || Error::Interface(format!("invalid price_date {price_date}"));

    let year = i16::try_from(price_date / 10_000).map_err(|_| invalid())?;
    let month = i8::try_from(price_date / 100 % 100).map_err(|_| invalid())?;
    let day = i8::try_from(price_date % 100).map_err(|_| invalid())?;
    let date = Date::new(year, month, day).map_err(|_| invalid())?;
    let seconds = date
        .to_zoned(TimeZone::UTC)
        .map_err(|_| invalid())?
        .timestamp()
        .as_second();

    i32::try_from(seconds.div_euclid(SECONDS_PER_DAY)).map_err(|_| invalid())
}

fn compact(date: Date) -> String {
    format!("{:04}{:02}{:02}", date.year(), date.month(), date.day())
}
