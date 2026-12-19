use serde_json::{json, Map, Value};

use super::spec::{EndpointSpec, Method};

/// An OpenAPI 3.1 document for a service's endpoints.
///
/// `server` is the URL the service can be reached at, when known. Names written
/// `<token>` become path parameters (`{token}`).
pub fn document(title: &str, server: Option<&str>, specs: &[EndpointSpec]) -> Value {
    let mut paths: Map<String, Value> = Map::new();
    for spec in specs {
        let (path, parameters) = path_of(&spec.name);
        let entry = paths
            .entry(path)
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .expect("a path item is an object");
        for method in &spec.methods {
            entry.insert(method.as_str().to_string(), operation(spec, *method, &parameters));
        }
    }

    let mut document = json!({
        "openapi": "3.1.0",
        "info": { "title": title, "version": env!("CARGO_PKG_VERSION") },
        "paths": paths,
        "components": {
            "schemas": {
                "Error": {
                    "type": "object",
                    "required": ["error"],
                    "properties": { "error": { "type": "string" } },
                },
            },
        },
    });
    if let Some(url) = server {
        document["servers"] = json!([{ "url": url }]);
    }
    document
}

/// `accounts/<token>/orders` -> (`/accounts/{token}/orders`, [`token`]).
fn path_of(name: &str) -> (String, Vec<String>) {
    let mut parameters = Vec::new();
    let segments: Vec<String> = name
        .split('/')
        .map(|segment| match segment.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
            Some(parameter) => {
                parameters.push(parameter.to_string());
                format!("{{{parameter}}}")
            }
            None => segment.to_string(),
        })
        .collect();
    (format!("/{}", segments.join("/")), parameters)
}

fn operation_id(method: Method, name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("{}_{}", method.as_str(), cleaned.trim_matches('_'))
}

fn error(description: &str) -> Value {
    json!({
        "description": description,
        "content": {
            "application/json": { "schema": { "$ref": "#/components/schemas/Error" } },
        },
    })
}

/// A GET takes its arguments in the query string, one parameter per property of
/// the request schema.
fn query_parameters(request: Option<&Value>) -> Vec<Value> {
    let Some(schema) = request else { return Vec::new() };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| {
            properties
                .iter()
                .map(|(name, schema)| {
                    json!({
                        "name": name,
                        "in": "query",
                        "required": required.contains(&name.as_str()),
                        "schema": schema,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn operation(spec: &EndpointSpec, method: Method, path_parameters: &[String]) -> Value {
    let mut operation = Map::new();
    operation.insert("operationId".into(), json!(operation_id(method, &spec.name)));
    if let Some(summary) = &spec.summary {
        operation.insert("summary".into(), json!(summary));
    }

    let mut parameters: Vec<Value> = path_parameters
        .iter()
        .map(|name| json!({ "name": name, "in": "path", "required": true, "schema": { "type": "string" } }))
        .collect();
    match method {
        Method::Get => parameters.extend(query_parameters(spec.request.as_ref())),
        Method::Put | Method::Post => {
            let schema = spec.request.clone().unwrap_or_else(|| json!({}));
            operation.insert(
                "requestBody".into(),
                json!({ "required": true, "content": { "application/json": { "schema": schema } } }),
            );
        }
        Method::Delete => {}
    }
    if !parameters.is_empty() {
        operation.insert("parameters".into(), Value::Array(parameters));
    }

    let response = spec.response.clone().unwrap_or_else(|| json!({}));
    operation.insert(
        "responses".into(),
        json!({
            "200": { "description": "OK", "content": { "application/json": { "schema": response } } },
            "400": error("Bad value"),
            "404": error("Unknown endpoint"),
            "405": error("Method not allowed for this endpoint"),
            "500": error("Internal error"),
        }),
    );
    Value::Object(operation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_each_method_with_the_shared_error_shape() {
        let specs = [EndpointSpec::new("/daily", [Method::Get, Method::Post]).summary("Daily bars")];
        let doc = document("feed", Some("http://127.0.0.1:8765"), &specs);

        assert_eq!(doc["openapi"], "3.1.0");
        assert_eq!(doc["info"]["title"], "feed");
        assert_eq!(doc["servers"][0]["url"], "http://127.0.0.1:8765");
        let get = &doc["paths"]["/daily"]["get"];
        let post = &doc["paths"]["/daily"]["post"];
        assert_eq!(get["summary"], "Daily bars");
        assert!(get.get("requestBody").is_none(), "GET carries no body");
        assert_eq!(post["requestBody"]["required"], true);
        for operation in [get, post] {
            for status in ["200", "400", "404", "405", "500"] {
                assert!(operation["responses"][status].is_object(), "{status}");
            }
        }
        assert_eq!(doc["paths"]["/daily"].as_object().unwrap().len(), 2);
    }

    #[test]
    fn angle_brackets_become_path_parameters() {
        let specs = [EndpointSpec::new("accounts/<token>/orders", [Method::Get])];
        let doc = document("broker", None, &specs);

        let operation = &doc["paths"]["/accounts/{token}/orders"]["get"];
        assert_eq!(operation["parameters"][0]["name"], "token");
        assert_eq!(operation["parameters"][0]["in"], "path");
        assert_eq!(operation["operationId"], "get_accounts__token__orders");
        assert!(doc.get("servers").is_none());
    }

    #[test]
    fn get_arguments_are_query_parameters_from_the_request_schema() {
        let schema = json!({
            "type": "object",
            "required": ["symbol"],
            "properties": { "symbol": { "type": "string" }, "days": { "type": "integer" } },
        });
        let specs = [EndpointSpec::new("quotes", [Method::Get]).request(schema)];
        let doc = document("feed", None, &specs);

        let parameters = doc["paths"]["/quotes"]["get"]["parameters"].as_array().unwrap();
        let symbol = parameters.iter().find(|p| p["name"] == "symbol").unwrap();
        let days = parameters.iter().find(|p| p["name"] == "days").unwrap();
        assert_eq!(symbol["in"], "query");
        assert_eq!(symbol["required"], true);
        assert_eq!(days["required"], false);
        assert_eq!(days["schema"]["type"], "integer");
    }
}
