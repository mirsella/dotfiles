//! Tool schemas without what only costs an agent context.

use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;
use serde_json::{Map, Value};

/// Says nothing an agent needs. Clients that show schemas as types turn these into comments.
const NOISE: [&str; 5] = ["$schema", "title", "format", "minimum", "default"];

pub fn tidy<S>(router: &mut ToolRouter<S>) {
    for route in router.map.values_mut() {
        let tool = &mut route.attr;
        let schemas = [Some(&mut tool.input_schema), tool.output_schema.as_mut()];
        for schema in schemas.into_iter().flatten() {
            tidy_object(Arc::make_mut(schema));
        }
    }
}

fn tidy_object(schema: &mut Map<String, Value>) {
    for key in NOISE {
        schema.remove(key);
    }
    // Leaving an optional value out is enough; null is never needed or returned.
    if let Some(Value::Array(types)) = schema.get_mut("type") {
        types.retain(|kind| kind != "null");
        if let [only] = &mut types[..] {
            let only = only.take();
            schema.insert("type".into(), only);
        }
    }
    // These hold schemas by name, and a name can be `title` too.
    for key in ["properties", "$defs"] {
        if let Some(Value::Object(named)) = schema.get_mut(key) {
            named.values_mut().for_each(tidy_value);
        }
    }
    for key in ["items", "additionalProperties"] {
        if let Some(inner) = schema.get_mut(key) {
            tidy_value(inner);
        }
    }
}

fn tidy_value(schema: &mut Value) {
    if let Value::Object(schema) = schema {
        tidy_object(schema);
    }
}
