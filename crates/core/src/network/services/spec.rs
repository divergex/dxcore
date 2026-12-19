use serde_json::Value;

/// The HTTP verbs a service's endpoints answer. `Put` is the service-level `Set`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Method {
    Get,
    Put,
    Post,
    Delete,
}

impl Method {
    /// The lower-case name OpenAPI uses for the operation.
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "get",
            Method::Put => "put",
            Method::Post => "post",
            Method::Delete => "delete",
        }
    }
}

/// What one endpoint accepts and returns. `request` and `response` are JSON
/// Schemas; without them the endpoint is documented as taking and returning any JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct EndpointSpec {
    pub name: String,
    pub methods: Vec<Method>,
    pub summary: Option<String>,
    pub request: Option<Value>,
    pub response: Option<Value>,
}

impl EndpointSpec {
    pub fn new(name: impl AsRef<str>, methods: impl IntoIterator<Item = Method>) -> Self {
        Self {
            name: name.as_ref().trim_start_matches('/').to_string(),
            methods: methods.into_iter().collect(),
            summary: None,
            request: None,
            response: None,
        }
    }

    pub fn summary(mut self, summary: impl Into<String>) -> Self {
        self.summary = Some(summary.into());
        self
    }

    pub fn request(mut self, schema: Value) -> Self {
        self.request = Some(schema);
        self
    }

    pub fn response(mut self, schema: Value) -> Self {
        self.response = Some(schema);
        self
    }
}
