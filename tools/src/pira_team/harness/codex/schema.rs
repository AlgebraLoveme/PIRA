//! Native API inventory plus validation of the exact requests Team sends.
use crate::{Options, create};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const CONTRACT: &str = include_str!("../../backend_contract.json");
const GUIDE: &str = "Install/update the native Codex CLI on this execution host (https://developers.openai.com/codex/app-server/); Team requires the published app-server API and strict-config support. No model call was started by this preflight.";

pub fn contract() -> Value {
    serde_json::from_str(CONTRACT).expect("embedded backend contract")
}

pub fn preflight(
    options: &Options,
    run: &Path,
    dir: &Path,
) -> Result<jsonschema::Validator, String> {
    let mut command = Command::new(options.authentication.program());
    options.authentication.apply(&mut command);
    command.env("CODEX_HOME", run.join("codex-home"));
    if options.temp_workspace.is_some() {
        command.envs(crate::worker_temp_environment(options));
    }
    preflight_using(options, dir, command, None)
}

pub(super) fn metadata_preflight(
    options: &Options,
    dir: &Path,
    command: Command,
) -> Result<jsonschema::Validator, String> {
    preflight_using(options, dir, command, Some(Duration::from_secs(3)))
}

fn preflight_using(
    options: &Options,
    dir: &Path,
    mut cmd: Command,
    timeout: Option<Duration>,
) -> Result<jsonschema::Validator, String> {
    let output = dir.join("backend-schema");
    fs::create_dir(&output).map_err(|e| format!("create backend schema directory: {e}"))?;
    cmd.args([
        "app-server",
        "generate-json-schema",
        "--experimental",
        "--out",
    ])
    .arg(&output)
    .current_dir(dir)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(create(&dir.join("backend-check.log"))?);
    if crate::CANCELLED.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("interrupted before native schema generation".into());
    }
    let (mut child, scope) =
        crate::runtime::spawn_recorded(&mut cmd, &dir.join("schema-process.json"))
            .map_err(|e| format!("generate native Codex schema: {e}"))?;
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    let status = loop {
        let result = if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            Err("native metadata schema generation deadline exceeded; no mutation sent".to_owned())
        } else if crate::CANCELLED.load(std::sync::atomic::Ordering::SeqCst) {
            Err("interrupted during native schema generation".to_owned())
        } else {
            scope
                .try_wait(&mut child)
                .map_err(|e| format!("wait for native schema generation: {e}"))
        };
        match result {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                scope.terminate();
                let _ = child.kill();
                let _ = scope.wait(&mut child);
                return Err(error);
            }
        }
    };
    if !status.success() {
        return Err(format!(
            "native schema generation failed ({status}); see backend-check.log"
        ));
    }
    let check = || -> Result<jsonschema::Validator, String> {
        let mut schemas = contract()["schemas"].as_object().unwrap().clone();
        let tier_response = schemas
            .remove("v2/TurnSettingsUpdateResponse.json")
            .unwrap();
        let tier_method = schemas["ClientRequest.json"]["methods"]["turn/settings/update"].clone();
        schemas.get_mut("ClientRequest.json").unwrap()["methods"]
            .as_object_mut()
            .unwrap()
            .remove("turn/settings/update");
        let live_tier_response = read_schema(&output.join("v2/TurnSettingsUpdateResponse.json"))
            .and_then(|schema| inventory(&schema, &tier_response))
            .is_ok();
        let mut request = None;
        for (file, expected) in schemas {
            let path = output.join(&file);
            let mut schema = read_schema(&path).map_err(|e| format!("{file}: {e}"))?;
            inventory(&schema, &expected).map_err(|e| format!("{file}: {e}"))?;
            if file == "ClientNotification.json" {
                let validator = jsonschema::validator_for(&schema)
                    .map_err(|e| format!("unsupported native notification schema: {e}"))?;
                validate_request(&validator, &json!({"method":"initialized"}))?;
            }
            if file == "ClientRequest.json" {
                let live_tier_request = inventory(
                    &schema,
                    &json!({"methods":{"turn/settings/update":tier_method}}),
                )
                .is_ok();
                if !live_tier_response || !live_tier_request {
                    // Keep ordinary work available; outgoing live controls fail validation.
                    if let Some(variants) = schema["oneOf"].as_array_mut() {
                        variants.retain(|variant| {
                            !variant["properties"]["method"]["enum"]
                                .as_array()
                                .is_some_and(|methods| {
                                    methods.contains(&json!("turn/settings/update"))
                                })
                        });
                    }
                }
                published_fields_only(&mut schema);
                request = Some(
                    jsonschema::options()
                        .build(&schema)
                        .map_err(|e| format!("unsupported native request schema: {e}"))?,
                );
            }
        }
        let request = request.ok_or("missing native request schema")?;
        validate_examples(&request, options)?;
        Ok(request)
    };
    check().map_err(|e| format!("unsupported Codex backend: {e}. {GUIDE}"))
}

// Optional: old single-turn backends do not need the Goal supervision API.
pub(crate) fn goal_capability(dir: &Path) -> Result<(), String> {
    let root = dir.join("backend-schema");
    let contract: Value = serde_json::from_str(include_str!("goal_contract.json")).unwrap();
    for (file, expected) in contract.as_object().unwrap() {
        inventory(&read_schema(&root.join(file))?, expected)?;
    }
    Ok(())
}

// Mutation support is optional and must not disable ordinary goal supervision.
pub(crate) fn goal_mutation_capability(dir: &Path) -> Result<(), String> {
    goal_capability(dir)?;
    let root = dir.join("backend-schema");
    let contract: Value = serde_json::from_str(include_str!("goal_control_contract.json")).unwrap();
    for (file, expected) in contract.as_object().unwrap() {
        inventory(&read_schema(&root.join(file))?, expected)?;
    }
    Ok(())
}

fn read_schema(path: &Path) -> Result<Value, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
        return Err("expected a regular schema file <=16 MiB".into());
    }
    serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|_| "invalid schema JSON".into())
}

pub fn validate_request(validator: &jsonschema::Validator, request: &Value) -> Result<(), String> {
    validator.validate(request).map_err(|error| format!(
        "unsupported Codex {} request at {} (native schema {}); update Codex/Team to compatible builds",
        request["method"].as_str().unwrap_or("RPC"), error.instance_path, error.schema_path
    ))
}

pub(crate) fn resume_params(validator: &jsonschema::Validator, mut params: Value) -> Value {
    // Team consumes thread identity/permissions, not historical turns. Probe the
    // published-fields-only schema rather than assuming a particular CLI version.
    params["excludeTurns"] = json!(true);
    if !validator.is_valid(&json!({"id":1,"method":"thread/resume","params":params})) {
        // Older schemas retain their bounded legacy resume behavior.
        params.as_object_mut().unwrap().remove("excludeTurns");
    }
    params
}

fn validate_examples(validator: &jsonschema::Validator, options: &Options) -> Result<(), String> {
    let id = "00000000-0000-0000-0000-000000000001";
    let mut thread = json!({"model":options.model,"cwd":options.cwd,"sandbox":options.execution.mode,"config":super::execution_config(&options.execution),
        "approvalPolicy":"never","baseInstructions":"probe","developerInstructions":""});
    let text = json!([{"type":"text","text":"probe"}]);
    let mut examples = vec![
        (
            "initialize",
            json!({"clientInfo":{"name":"pira_team","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}),
        ),
        (
            "thread/inject_items",
            json!({"threadId":id,"items":[{"type":"message","role":"developer","content":[{"type":"input_text","text":"probe"}]}]}),
        ),
        (
            "turn/start",
            json!({"threadId":id,"input":text,"model":options.model,"effort":options.effort,
            "cwd":options.cwd,"approvalPolicy":"never","sandboxPolicy":options.execution.sandbox,"serviceTierForTurn":options.service_tier.backend()}),
        ),
        (
            "turn/steer",
            json!({"threadId":id,"expectedTurnId":id,"input":text}),
        ),
        ("turn/interrupt", json!({"threadId":id,"turnId":id})),
    ];
    thread["ephemeral"] = json!(false);
    examples.push(("thread/start", thread.clone()));
    thread.as_object_mut().unwrap().remove("ephemeral");
    thread["threadId"] = json!(id);
    examples.push(("thread/resume", resume_params(validator, thread)));
    for (method, params) in examples {
        validate_request(validator, &json!({"id":1,"method":method,"params":params}))?;
    }
    Ok(())
}

fn fields(schema: &Value, expected: &Value) -> Result<(), String> {
    if let Some(fields) = expected.as_array() {
        for field in fields {
            let name = field.as_str().unwrap();
            if schema["properties"].get(name).is_none() {
                return Err(format!("missing published field {name}"));
            }
        }
    }
    Ok(())
}

fn variant<'a>(schema: &'a Value, tag: &str, value: &str) -> Result<&'a Value, String> {
    schema["oneOf"]
        .as_array()
        .and_then(|items| {
            items.iter().find(|item| {
                item["properties"][tag]["enum"]
                    .as_array()
                    .is_some_and(|values| values.contains(&json!(value)))
            })
        })
        .ok_or_else(|| format!("missing published {tag} {value} (unsupported schema layout)"))
}

fn inventory(schema: &Value, expected: &Value) -> Result<(), String> {
    if !schema.is_object() {
        return Err("expected a schema object".into());
    }
    fields(schema, &expected["fields"])?;
    if let Some(signals) = expected["signals"].as_array() {
        for signal in signals {
            variant(schema, "method", signal.as_str().unwrap())?;
        }
    }
    if let Some(methods) = expected["methods"].as_object() {
        for (method, params) in methods {
            let item = variant(schema, "method", method)?;
            let reference = item["properties"]["params"]["$ref"]
                .as_str()
                .and_then(|r| r.strip_prefix('#'))
                .ok_or("missing local parameter schema reference")?;
            let definition = schema
                .pointer(reference)
                .ok_or("missing parameter definition")?;
            fields(definition, params).map_err(|e| format!("{method}: {e}"))?;
        }
    }
    if let Some(definitions) = expected["definitions"].as_object() {
        for (name, expected) in definitions {
            fields(&schema["definitions"][name], expected).map_err(|e| format!("{name}: {e}"))?;
        }
    }
    if let Some(definitions) = expected["variants"].as_object() {
        for (name, variants) in definitions {
            for (tag, expected) in variants.as_object().unwrap() {
                fields(
                    variant(&schema["definitions"][name], "type", tag)?,
                    expected,
                )?;
            }
        }
    }
    Ok(())
}

fn published_fields_only(schema: &mut Value) {
    // JSON Schema normally permits unknown object fields. Team must not send fields the
    // backend does not publish: a silently ignored sandbox override is not compatibility.
    match schema {
        Value::Object(object) => {
            if object.get("type") == Some(&json!("object")) && object.contains_key("properties") {
                object.entry("additionalProperties").or_insert(json!(false));
            }
            for value in object.values_mut() {
                published_fields_only(value);
            }
        }
        Value::Array(items) => {
            for value in items {
                published_fields_only(value);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    // The registered test keeps its historical native-CI name in lib.rs.
    pub(crate) fn installed_native_schema_supports_team_requests() {
        let root = std::env::temp_dir().join(format!(
            "team-native-schema-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("codex-home")).unwrap();
        let options = options_for_schema(&root);
        let validator = preflight(&options, &root, &root).unwrap();
        goal_mutation_capability(&root).unwrap();
        use crate::lifecycle::goal::Action;
        for action in [
            Action::Set("proof".into()),
            Action::Edit("changed".into()),
            Action::Pause,
            Action::Resume,
            Action::Clear,
        ] {
            let before = if matches!(action, Action::Set(_)) {
                Value::Null
            } else {
                json!({"objective":"proof", "status":"paused"})
            };
            let (method, params) = super::super::goal::request(
                &action,
                &before,
                "00000000-0000-0000-0000-000000000001",
            )
            .unwrap();
            validate_request(&validator, &json!({"id":1,"method":method,"params":params})).unwrap();
        }
        for action in [Action::Set("proof".into()), Action::Edit("changed".into())] {
            let (method, params) = super::super::goal::live_request(
                &action,
                &Value::Null,
                "00000000-0000-0000-0000-000000000001",
            )
            .unwrap();
            validate_request(&validator, &json!({"id":1,"method":method,"params":params})).unwrap();
        }
        for network in [false, true] {
            let mut options = options_for_schema(&root);
            options.execution = crate::profile::Execution::from_context(&json!({
                "approval_policy":"never", "cwd":root,
                "sandbox_policy":{"type":"workspace-write","writable_roots":[],
                    "network_access":network,"exclude_tmpdir_env_var":true,"exclude_slash_tmp":true}
            }))
            .unwrap();
            for tier in [
                crate::profile::service_tier::Tier::Standard,
                crate::profile::service_tier::Tier::Fast,
            ] {
                options.service_tier = tier;
                validate_examples(&validator, &options).unwrap();
            }
        }
        fs::remove_dir_all(&root).unwrap();
    }

    fn options_for_schema(root: &Path) -> Options {
        crate::parse_using(
            &[
                "run",
                "--model",
                "schema-probe",
                "--effort",
                "high",
                "--task",
                "schema only",
                "--completion-gate",
                "schema only",
                "--cwd",
                root.to_str().unwrap(),
                "--store",
                root.to_str().unwrap(),
            ]
            .map(str::to_owned),
            || Ok(json!({"approval_policy":"never","sandbox_policy":{"type":"danger-full-access"},"permission_profile":{"type":"disabled"}})),
        )
        .unwrap()
    }

    #[test]
    fn missing_methods_and_ignored_fields_are_not_capabilities() {
        let mut schema = json!({"oneOf":[{"type":"object","properties":{
            "method":{"enum":["turn/start"]},"params":{"$ref":"#/definitions/Params"}
        }}],"definitions":{"Params":{"type":"object","properties":{"threadId":{"type":"string"}}}}});
        assert!(inventory(&schema, &json!({"methods":{"turn/interrupt":[]}})).is_err());
        assert!(
            inventory(
                &schema,
                &json!({"methods":{"turn/start":["sandboxPolicy"]}})
            )
            .is_err()
        );
        inventory(&schema, &json!({"methods":{"turn/start":["threadId"]}})).unwrap();
        published_fields_only(&mut schema);
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(validator.is_valid(&json!({"method":"turn/start","params":{"threadId":"t"}})));
        assert!(!validator.is_valid(
            &json!({"method":"turn/start","params":{"threadId":"t","sandboxPolicy":{}}})
        ));
        assert!(!validator.is_valid(&json!({"method":"turn/start","params":{"threadId":4}})));
    }
}
