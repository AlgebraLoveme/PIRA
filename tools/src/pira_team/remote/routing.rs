//! Local routing metadata is not a native run manifest or a delegation grant.
//! Each uncertain effect retains its signed identity before any SSH submission.
use super::*;
use crate::bookmarks;

const ROUTES: &str = ".remote-routes";

struct Route {
    dir: PathBuf,
    id: String,
    authority: PathBuf,
    envelope: Value,
}

fn present(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

impl Route {
    fn load(root: &Path, id: &str, issuer: &str) -> Result<Option<Self>, String> {
        storage::validate_run_id(id)?;
        let Some(root) = storage::managed::root_if_present(root)? else {
            return Ok(None);
        };
        let routes = root.join(ROUTES);
        if !present(&routes)? {
            return Ok(None);
        }
        existing(&routes, true)?;
        let dir = routes.join(id);
        if !present(&dir)? {
            return Ok(None);
        }
        existing(&dir, true)?;
        if present(&root.join(id))? {
            return Err("ambiguous local/remote run ID; no operation submitted".into());
        }
        let record = read(&dir.join("route.json"))?;
        if record.as_object().is_none_or(|o| o.len() != 4)
            || record["version"] != 1
            || record["run_id"] != id
            || record["envelope"]["grant"]["issuer"] != issuer
        {
            return Err("remote route unavailable/malformed for this main session".into());
        }
        let authority = PathBuf::from(text(&record, "authority")?);
        if !authority.is_absolute() {
            return Err("invalid local route authority path".into());
        }
        let route = Self {
            dir,
            id: id.into(),
            authority,
            envelope: record["envelope"].clone(),
        };
        let grant = route.verify(&route.envelope, issuer)?;
        if grant["op"] != "submit"
            || grant["args"][0] != "run"
            || format!("remote-{}", text(&grant, "nonce")?) != id
        {
            return Err("remote route differs from its signed initial allocation".into());
        }
        Ok(Some(route))
    }

    fn verify(&self, envelope: &Value, issuer: &str) -> Result<Value, String> {
        // Only public owner metadata is read here; signing secrets remain in ssh-keygen.
        existing(&self.authority, false)?;
        let owner_path = appended(&self.authority, ".owner.json");
        existing(&owner_path, false)?;
        let owner = read(&owner_path)?;
        let public = text(&owner, "public")?;
        if owner["version"] != VERSION
            || owner["issuer"] != issuer
            || envelope["grant"]["issuer"] != issuer
            || public.split_whitespace().count() != 2
            || !public.starts_with("ssh-ed25519 ")
            || public.contains(['\n', '\r'])
        {
            return Err("remote route authority is not bound to this verified main".into());
        }
        let anchor = format!("{issuer} namespaces=\"{NAMESPACE}\" {public}\n");
        verify_with_keys(envelope, anchor.as_bytes())
    }

    fn cli(&self, grant: &Value, diagnostics: &SharedDiagnostics) -> Result<Client, String> {
        Ok(Client {
            diagnostics: Rc::clone(diagnostics),
            endpoint: self.envelope["grant"]["endpoint"].clone(),
            authority: self.authority.clone(),
            state: self.dir.clone(),
            id: text(grant, "request_id")?.into(),
            run_request: grant["run_request"].as_str().map(str::to_owned),
            operation: grant["operation_id"].as_str().map(str::to_owned),
            cwd: grant["cwd"].as_str().map(str::to_owned),
            detach: false,
            artifact: false,
            file: None,
            args: strings(&grant["args"])?,
        })
    }

    fn pending(&self, op: &str, issuer: &str) -> Result<Option<Value>, String> {
        let path = self.dir.join(format!("pending-{op}.json"));
        if !present(&path)? {
            return Ok(None);
        }
        let envelope = read(&path)?;
        let grant = self.verify(&envelope, issuer)?;
        same_owner(&self.envelope["grant"], &grant)?;
        let submitted = matches!(op, "resume" | "goal");
        let expected = if submitted { "submit" } else { op };
        if grant["op"] != expected
            || grant["args"][0] != op
            || (submitted && grant["run_request"] != self.envelope["grant"]["request_id"])
            || (!submitted && grant["request_id"] != self.envelope["grant"]["request_id"])
        {
            return Err("pending operation differs from its signed route binding".into());
        }
        Ok(Some(envelope))
    }

    fn done_path(&self, grant: &Value) -> Result<PathBuf, String> {
        let id = if grant["op"] == "submit" {
            text(grant, "request_id")?
        } else {
            text(grant, "operation_id")?
        };
        key(id)?;
        Ok(self.dir.join(format!("delivered-{id}.json")))
    }

    fn delivered(&self, grant: &Value) -> Result<bool, String> {
        let path = self.done_path(grant)?;
        if !present(&path)? {
            return Ok(false);
        }
        if read(&path)? != json!({"intent":logical(grant)}) {
            return Err("invalid retained operation delivery marker".into());
        }
        Ok(true)
    }

    fn mark_delivered(&self, grant: &Value) -> Result<(), String> {
        if !self.delivered(grant)? {
            write_new(&self.done_path(grant)?, &json!({"intent":logical(grant)}))?;
        }
        Ok(())
    }

    fn superseded(&self, envelope: &Value) -> Result<bool, String> {
        let path = self
            .done_path(&envelope["grant"])?
            .with_extension("superseded.json");
        if !present(&path)? {
            return Ok(false);
        }
        let record = read(&path)?;
        validate_target(&record["observed_target"])?;
        if record["envelope"] != *envelope
            || record["outcome"] != "unknown"
            || same_control_target(&record["observed_target"], &envelope["grant"]["target"])
        {
            return Err("invalid superseded-control record".into());
        }
        Ok(true)
    }

    fn observe_controls(&self, issuer: &str, target: &Value) -> Result<(), String> {
        validate_target(target)?;
        for op in ["steer", "interrupt"] {
            if let Some(envelope) = self.pending(op, issuer)?
                && !self.delivered(&envelope["grant"])?
                && !self.superseded(&envelope)?
                && !same_control_target(&envelope["grant"]["target"], target)
            {
                // Retain unknown outcome and old signed identity. Observing a
                // different native epoch does not acknowledge/reissue its effect.
                let path = self
                    .done_path(&envelope["grant"])?
                    .with_extension("superseded.json");
                write_new(
                    &path,
                    &json!({"envelope":envelope,"observed_target":target,"outcome":"unknown"}),
                )?;
            }
        }
        Ok(())
    }
}

pub(crate) fn reference_for(root: &Path, id: &str, issuer: &str) -> Result<Option<Value>, String> {
    Ok(Route::load(root, id, issuer)?.map(|_| json!({"run_id":id,"run_root":null})))
}

/// Search only retained, verified routes in the selected store. No discovery,
/// per-run content fetches, reconciliation writes, or new endpoint provisioning.
pub(crate) fn search(
    root: &Path,
    issuer: &str,
    selector: &str,
    pattern: &str,
    limit: usize,
    labels: &std::collections::BTreeMap<String, Vec<String>>,
) -> Result<Value, String> {
    search_using(
        root,
        issuer,
        selector,
        pattern,
        limit,
        labels,
        |batch, requests, diagnostics| {
            let route = &batch[0];
            let cli = route.cli(&route.envelope["grant"], diagnostics)?;
            let mut grant = cli.capability_request(issuer)?;
            grant["args"] = json!([
                "search",
                selector,
                pattern,
                limit.to_string(),
                requests.to_string()
            ]);
            validate_grant(&grant)?;
            let envelope = sign(&grant, &route.authority)?;
            let mut page = None;
            // Exit 0 alone does not justify suppressing a failed or partial reply.
            let mut check_reply = |bytes: &[u8]| {
                let reply = cli
                    .decode_reply(&envelope, bytes)
                    .map_err(|error| error.message)
                    .and_then(|result| validate_search_page(result, batch, limit));
                let complete = reply
                    .as_ref()
                    .is_ok_and(|result| result["errors"].as_array().unwrap().is_empty());
                page = Some(reply);
                complete
            };
            cli.exchange_raw(
                &envelope,
                None,
                transport::ExchangeMode::CheckedStreaming(&mut std::io::stderr(), &mut check_reply),
            )
            .map_err(|error| error.message)?;
            page.expect("successful transport checked the search reply")
        },
    )
}

fn validate_search_page(result: Value, batch: &[Route], limit: usize) -> Result<Value, String> {
    let matches = result["matches"]
        .as_array()
        .ok_or("invalid remote search hits")?;
    if matches.len() > limit || !result["has_more"].is_boolean() || !result["errors"].is_array() {
        return Err("invalid remote search page".into());
    }
    for hit in matches {
        if !batch.iter().any(|route| hit["run_id"] == route.id)
            || hit["excerpt"]
                .as_str()
                .is_none_or(|s| s.chars().count() > 240)
        {
            return Err("invalid remote search provenance/excerpt".into());
        }
    }
    Ok(result)
}

fn search_using(
    root: &Path,
    issuer: &str,
    selector: &str,
    pattern: &str,
    limit: usize,
    labels: &std::collections::BTreeMap<String, Vec<String>>,
    mut exchange: impl FnMut(&[Route], &Value, &SharedDiagnostics) -> Result<Value, String>,
) -> Result<Value, String> {
    let mut hits = Vec::new();
    let mut errors = Vec::new();
    let mut has_more = false;
    let routes = root.join(ROUTES);
    if !present(&routes)? {
        return Ok(json!({"matches":[],"has_more":false,"errors":[]}));
    }
    existing(&routes, true)?;
    let mut groups: std::collections::BTreeMap<String, Vec<Route>> = Default::default();
    for entry in fs::read_dir(&routes).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if storage::validate_run_id(&id).is_err() {
            continue;
        }
        // Another main's retained records are not this caller's search authority.
        if existing(&entry.path(), true).is_err() {
            continue;
        }
        let Ok(record) = read(&entry.path().join("route.json")) else {
            continue;
        };
        if record["envelope"]["grant"]["issuer"] != issuer {
            continue;
        }
        let label = crate::search::label_for(
            labels.get(&id).map(Vec::as_slice).unwrap_or_default(),
            selector,
            pattern,
        );
        if selector == "label" && label.is_none() {
            continue;
        }
        match Route::load(root, &id, issuer) {
            Ok(Some(route)) => {
                let group =
                    json!([route.envelope["grant"]["endpoint"], route.authority]).to_string();
                groups.entry(group).or_default().push(route);
            }
            _ => errors.push(json!({"run_id":id,"error":"retained remote route unavailable"})),
        }
    }
    for group in groups.values_mut() {
        group.sort_by(|a, b| a.id.cmp(&b.id));
        let diagnostics = SharedDiagnostics::default();
        for batch in group.chunks(crate::search::BATCH_SIZE) {
            let requests = json!(
                batch
                    .iter()
                    .map(|route| {
                        let label = crate::search::label_for(
                            labels.get(&route.id).map(Vec::as_slice).unwrap_or_default(),
                            selector,
                            pattern,
                        );
                        json!([route.envelope["grant"]["request_id"], label])
                    })
                    .collect::<Vec<_>>()
            );
            match exchange(batch, &requests, &diagnostics) {
                Ok(result) => {
                    hits.extend(result["matches"].as_array().unwrap().iter().cloned());
                    has_more |= result["has_more"] == true;
                    if !result["errors"].as_array().unwrap().is_empty() {
                        errors.push(json!({"run_ids":batch.iter().map(|r| &r.id).collect::<Vec<_>>(),
                            "error":"retained remote content unavailable"}));
                    }
                }
                Err(_) => errors.push(json!({"run_ids":batch.iter().map(|r| &r.id).collect::<Vec<_>>(),
                    "error":"retained remote search unavailable; endpoint may lack retained-search support"})),
            }
        }
    }
    let mut result = crate::search::page(hits, limit);
    if has_more {
        result["has_more"] = json!(true);
    }
    result["errors"] = json!(errors);
    Ok(result)
}

// Compatibility submissions with explicit request IDs use the same ordinary
// route index, irrespective of their explicit transport controller directory.
pub(super) fn retain_transport(cli: &Client, envelope: &Value) -> Result<(), String> {
    let root = storage::managed::create_root(&storage::default_root()?)?;
    let route = retain_at(&root, cli, envelope)?;
    eprintln!("pira_team run_id: {}", route.id);
    Ok(())
}

fn retain_at(root: &Path, cli: &Client, envelope: &Value) -> Result<Route, String> {
    validate_grant(&envelope["grant"])?;
    let routes = root.join(ROUTES);
    directory(&routes)?;
    let issuer = text(&envelope["grant"], "issuer")?;
    let id = format!("remote-{}", text(&envelope["grant"], "nonce")?);
    if let Some(route) = Route::load(root, &id, issuer)? {
        if logical(&route.envelope["grant"]) != logical(&envelope["grant"])
            || route.authority != cli.authority
        {
            return Err("retained route differs from transport submission".into());
        }
        return Ok(route);
    } else {
        if present(&root.join(&id))? {
            return Err("ambiguous local/remote run ID".into());
        }
        let dir = routes.join(&id);
        directory(&dir)?;
        write_new(
            &dir.join("route.json"),
            &json!({"version":1,"run_id":id,
            "authority":cli.authority,"envelope":envelope}),
        )?;
    }
    Route::load(root, &id, issuer)?.ok_or("retained route disappeared".into())
}

pub(super) fn resolve(args: &[String]) -> Result<(), String> {
    let context = verified_caller(args)?;
    let (root, target) = selection(args)?;
    if args.iter().enumerate().skip(1).any(|(i, arg)| {
        i != target
            && arg != "--store"
            && args.get(i.wrapping_sub(1)).map(String::as_str) != Some("--store")
    }) {
        return Err("expected resolve REQUEST_ID [--store DIR]".into());
    }
    key(&args[target])?;
    let issuer = text(&context, "caller_thread_id")?;
    let root = storage::managed::root_if_present(&root)?
        .ok_or("request unavailable to this main session")?;
    let routes = root.join(ROUTES);
    existing(&routes, true)?;
    let mut found = None;
    for entry in fs::read_dir(&routes).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        existing(&entry.path(), true)?;
        let id = entry
            .file_name()
            .into_string()
            .map_err(|_| "invalid route name")?;
        // A route for another main is not this caller's authority to inspect.
        let record = read(&entry.path().join("route.json"))?;
        if record["envelope"]["grant"]["issuer"] != issuer {
            continue;
        }
        let route = Route::load(&root, &id, issuer)?.ok_or("route disappeared")?;
        if route.envelope["grant"]["request_id"] == args[target] {
            if found.is_some() {
                return Err(
                    "request ID is ambiguous across retained routes; use the pre-submit run_id"
                        .into(),
                );
            }
            found = Some(route.id);
        }
    }
    let id = found.ok_or("request unavailable to this main session")?;
    println!(
        "{}",
        json!({"run_id":id,"status":"unknown","run_root":null,"handoff_path":null})
    );
    Ok(())
}

fn set_launch_identity(args: &mut Vec<String>, root: &Path, request: String) {
    let mut generated = vec!["--request-id".into(), request];
    if !has_option(args, "--remote-state") {
        generated.extend([
            "--remote-state".into(),
            root.join(".remote-controller")
                .to_string_lossy()
                .into_owned(),
        ]);
    }
    args.splice(1..1, generated);
}

pub(super) fn launch(args: &[String]) -> Result<(), String> {
    let context = verified_root(args)?;
    let issuer = text(&context, "caller_thread_id")?;
    execute_policy(&context, issuer)?;
    let mut forwarded = vec!["run".into()];
    let (mut store, mut label) = (None, None);
    let mut rest = cli::tokens(args.get(1..).unwrap_or_default());
    while let Some(token) = rest.next() {
        let arg = token.raw;
        let name = token.name;
        if matches!(name, "--store" | "--label") {
            let value = token
                .value
                .ok_or_else(|| format!("missing {name}"))?
                .to_owned();
            crate::set_once(
                if name == "--store" {
                    &mut store
                } else {
                    &mut label
                },
                value,
                name,
            )?;
        } else {
            forwarded.extend(token.words.iter().cloned());
            if arg == "--" {
                forwarded.extend(rest.flat_map(|token| token.words.iter().cloned()));
                break;
            }
            if arg.starts_with('-') && token.flag.is_none() && token.value.is_none() {
                return Err(format!("missing {arg}"));
            }
        }
    }
    if let Some(label) = &label {
        bookmarks::validate_label(label)?;
    }
    if store.as_deref() == Some("") {
        return Err("--store must not be empty".into());
    }
    let root = store
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(storage::default_root)?;
    let root = storage::managed::create_root(&root)?;
    let routes = root.join(ROUTES);
    directory(&routes)?;
    let request = random()?;
    // Legacy explicit request-ID transport remains available. Normal launch IDs
    // and their location are generated and retained by the launcher, not MAIN.
    set_launch_identity(&mut forwarded, &root, request);
    let diagnostics = SharedDiagnostics::default();
    bootstrap::prepare(&mut forwarded, &root, &context, &diagnostics)?;
    let cli = Client::parse(&forwarded, diagnostics)?;
    let grant = cli.grant("submit", issuer, Some(&execution(&context)))?;
    validate_grant(&grant)?;
    let envelope = sign(&grant, &cli.authority)?;
    directory(&cli.state)?;
    write_new(&cli.state.join(format!("{}.json", cli.id)), &envelope)?;
    let route = retain_at(&root, &cli, &envelope)?;
    // Publish the recoverable ID before even capability negotiation. A lost
    // connection or killed client never requires a second launch.
    eprintln!("pira_team run_id: {}", route.id);
    eprintln!(
        "pira_team: remote run retained; use read {} manifest.json after disconnection; only explicit resume starts another turn",
        route.id
    );
    if let Some(label) = label {
        bookmarks::assign(&root, &route.id, &label)?;
    }
    cli.negotiate(issuer, "run", requests_subteam(&cli.args))?;
    let result = cli
        .exchange(&route.envelope)
        .map_err(|e| recovery_error(&route, e))?;
    validate_view(&route, &result, &cli.id)?;
    let result = if cli.detach {
        result
    } else {
        wait(&route, &cli, issuer, result)?
    };
    output(
        &route,
        &cli,
        issuer,
        &result,
        output_mode(&cli.args, "artifact")?,
    )
}

fn recovery_error(route: &Route, error: String) -> String {
    format!(
        "{error}; retained run {}; use ordinary read {} manifest.json to recover, not another run/resume",
        route.id, route.id
    )
}

// Parse only routing selection, leaving full option validation to the operation.
fn selection(args: &[String]) -> Result<(PathBuf, usize), String> {
    if args[0] == "goal" {
        let goal = cli::goal(args)?;
        return Ok((
            goal.store
                .map(PathBuf::from)
                .map(Ok)
                .unwrap_or_else(storage::default_root)?,
            goal.target,
        ));
    }
    let mut root = None;
    let mut target = None;
    for token in cli::tokens(args.get(1..).unwrap_or_default()) {
        let index = token.index + 1;
        if token.raw == "--" {
            target.get_or_insert(index + 1);
            break;
        }
        if token.raw == "--store" {
            root = Some(PathBuf::from(token.value.ok_or("missing --store")?));
        } else if !token.raw.starts_with('-') {
            target.get_or_insert(index);
        }
    }
    let target = target.filter(|i| *i < args.len()).ok_or("missing RUN_ID")?;
    Ok((root.map(Ok).unwrap_or_else(storage::default_root)?, target))
}

pub(super) fn dispatch(args: &mut [String]) -> Option<Result<(), String>> {
    dispatch_using(args, crate::subteam::authorize)
}

fn dispatch_using(
    args: &mut [String],
    authorize: impl FnOnce(&[String]) -> Result<(), String>,
) -> Option<Result<(), String>> {
    if !matches!(
        args[0].as_str(),
        "read" | "path" | "resume" | "steer" | "interrupt" | "tier" | "wait" | "goal"
    ) {
        return None;
    }
    if let Err(error) = authorize(args) {
        return Some(Err(error));
    }
    let (root, target) = match selection(args) {
        Ok(value) => value,
        Err(e) => return Some(Err(e)),
    };
    let issuer = match profile::caller_session() {
        Ok(value) => value,
        Err(e) => return Some(Err(e)),
    };
    if let Some(label) = args[target].strip_prefix('@') {
        args[target] = match bookmarks::resolve_for(&root, label, &issuer) {
            Ok(id) => id,
            Err(e) => return Some(Err(e)),
        };
    }
    let route = match Route::load(&root, &args[target], &issuer) {
        Ok(Some(route)) => route,
        Ok(None) => return None,
        Err(e) if args[0] == "goal" => return Some(Err(goal_stage("local preparation")(e))),
        Err(e) => return Some(Err(e)),
    };
    Some(ordinary(&route, args, target))
}

fn validate_view(route: &Route, view: &Value, request: &str) -> Result<(), String> {
    if view["accepted"] != true || view["run_id"] != route.id || view["request_id"] != request {
        return Err("remote response differs from retained run/request identity".into());
    }
    let manifest = &view["manifest"];
    if !manifest.is_null()
        && (manifest["run_id"] != route.id
            || manifest["creator_main_session_id"] != route.envelope["grant"]["issuer"]
            || manifest.get("parent_run_id") != Some(&Value::Null))
    {
        return Err("remote manifest differs from signed root ownership".into());
    }
    Ok(())
}

fn observe(route: &Route, cli: &Client, context: &Value) -> Result<Value, String> {
    let result = cli
        .observe(text(context, "caller_thread_id")?)
        .map_err(|e| recovery_error(route, e))?;
    if result["accepted"] == false
        && result["status"] == "not_found"
        && result["request_id"] == cli.id
    {
        return Err(format!(
            "remote submission not accepted; read/wait never starts work; use explicit resume {} to retry the retained initial request",
            route.id
        ));
    }
    validate_view(route, &result, &cli.id)?;
    Ok(result)
}

fn reconcile_submission(
    route: &Route,
    cli: &Client,
    context: &Value,
    envelope: &Value,
) -> Result<Value, String> {
    let issuer = text(context, "caller_thread_id")?;
    let mut result = cli.observe(issuer).map_err(|e| recovery_error(route, e))?;
    if result["accepted"] == false
        && result["status"] == "not_found"
        && result["request_id"] == cli.id
    {
        // No server claim exists. Recover the exact intended turn, never resume.
        // Refresh validity only with current equivalent execution authority and
        // keep the original nonce/allocation, request ID and signed payload.
        execute_policy(context, issuer)?;
        if execution(context) != envelope["grant"]["context"] {
            return Err("unaccepted submission requires its original execution context; no replay under changed authority".into());
        }
        let mut grant = envelope["grant"].clone();
        let time = now()?;
        grant["issued_at"] = json!(time);
        grant["expires_at"] = json!(time + VALIDITY);
        let refreshed = sign(&grant, &route.authority)?;
        let metadata = cli.metadata(issuer)?;
        if cli.args[0] == "resume" {
            let initial = route.cli(&route.envelope["grant"], &cli.diagnostics)?;
            let retained = initial.observe(issuer)?;
            require_resume_capabilities(&metadata, &retained, &route.envelope["grant"], &cli.args)?;
        } else {
            require_capabilities(&metadata, "run", requests_subteam(&cli.args))?;
        }
        result = cli
            .exchange(&refreshed)
            .map_err(|e| recovery_error(route, e))?;
    }
    validate_view(route, &result, &cli.id)?;
    Ok(result)
}

fn wait(route: &Route, cli: &Client, issuer: &str, result: Value) -> Result<Value, String> {
    wait_using(
        route,
        cli,
        result,
        notification_acknowledgement(issuer),
        |timeout, mode| cli.exchange_with(&cli.signed_observation(issuer, &cli.id)?, timeout, mode),
    )
}

fn wait_using(
    route: &Route,
    cli: &Client,
    mut result: Value,
    mut acknowledgement: crate::notifications::Acknowledgement,
    mut observe: impl FnMut(
        Option<Duration>,
        transport::ExchangeMode<'_>,
    ) -> Result<Value, ExchangeError>,
) -> Result<Value, String> {
    let startup = Instant::now();
    let cancelled = || crate::CANCELLED.load(std::sync::atomic::Ordering::SeqCst);
    let disconnected = || {
        recovery_error(
            route,
            "waiting client disconnected; server worker was not interrupted".into(),
        )
    };
    let mut delivery_failed = false;
    loop {
        validate_view(route, &result, &cli.id)?;
        if !delivery_failed
            && let Err(error) =
                crate::notifications::remote(&cli.state, &result, &mut acknowledgement)
        {
            crate::notice(format_args!(
                "pira_team: notification delivery deferred: {error}"
            ));
            delivery_failed = true;
        }
        let status = result["manifest"]["status"].as_str();
        if !result["manifest"].is_null() && status != Some("running") {
            terminal_status(&result)?;
        }
        if !result["operation_result"].is_null() && result["manifest"]["status"] != "running" {
            return Ok(result);
        }
        if cancelled() {
            return Err(disconnected());
        }
        // A freshly accepted supervisor can be starting before its lock appears.
        // Do not mistake that race for completion or launch a replacement.
        if result["accounting_may_be_incomplete"] == true
            && (!result["manifest"].is_null() || startup.elapsed() > Duration::from_secs(5))
        {
            return Err(recovery_error(
                route,
                "supervisor settlement unknown; inspect retained diagnostics; no automatic replay"
                    .into(),
            ));
        }
        std::thread::sleep(Duration::from_secs(1));
        // Buffer even the failed poll: its diagnostics must not delay launching
        // the reconnect. Only deliver output after any owned SSH child settles.
        let mut diagnostics = transport::DeferredDiagnostics::default();
        let mut attempted_reconnect = false;
        let mode = if status == Some("running") {
            transport::ExchangeMode::ReconnectEligible(&mut diagnostics)
        } else {
            transport::ExchangeMode::BufferedWait(&mut diagnostics)
        };
        let next = match observe(None, mode) {
            Err(error) if error.transient && status == Some("running") => {
                let retry_at = Instant::now() + Duration::from_millis(250);
                while !cancelled() && Instant::now() < retry_at {
                    std::thread::sleep(Duration::from_millis(10));
                }
                if cancelled() {
                    Err(disconnected())
                } else {
                    attempted_reconnect = true;
                    // A failed reconnect exits; a new validated running view permits another.
                    observe(
                        Some(Duration::from_secs(10)),
                        transport::ExchangeMode::BufferedWait(&mut diagnostics),
                    )
                    .map_err(|error| {
                        recovery_error(route, format!("SSH reconnect failed: {}", error.message))
                    })
                }
            }
            outcome => outcome.map_err(|error| recovery_error(route, error.message)),
        };
        diagnostics.emit();
        if attempted_reconnect {
            crate::notice(format_args!(
                "attempted one SSH reconnect to observe retained run {}",
                route.id
            ));
        }
        result = next?;
    }
}

fn terminal_status(result: &Value) -> Result<&str, String> {
    let status = &result["manifest"]["status"];
    status
        .as_str()
        .filter(|_| lifecycle::settlement::terminal(status))
        .ok_or_else(|| "remote terminal status missing/unknown; inspect retained manifest".into())
}

fn write_wait_result(route: &Route, result: &Value, out: &mut impl Write) -> Result<(), String> {
    let status = terminal_status(result)?;
    writeln!(
        out,
        "{}",
        json!({"run_id":route.id,"status":status,"run_root":null,"handoff_path":null})
    )
    .and_then(|()| out.flush())
    .map_err(|e| e.to_string())
}

fn output_mode(args: &[String], default: &str) -> Result<String, String> {
    let mut result = default.to_owned();
    for token in cli::tokens(args.get(1..).unwrap_or_default()) {
        if token.raw == "--" {
            break;
        }
        if token.raw == "--output" {
            result = token.value.ok_or("missing --output")?.to_owned();
        }
    }
    if !["artifact", "answer"].contains(&result.as_str()) {
        return Err("invalid --output".into());
    }
    Ok(result)
}

fn file_content(
    route: &Route,
    cli: &Client,
    issuer: &str,
    relative: Option<&str>,
) -> Result<String, String> {
    let mut request = cli.grant("read", issuer, None)?;
    request["args"] = json!(["read"]);
    request["cwd"] = Value::Null;
    request["run_request"] = Value::Null;
    request["operation_id"] = Value::Null;
    request["artifact"] = json!(relative.is_none());
    request["file"] = json!(relative);
    let result = cli.exchange(&sign(&request, &route.authority)?)?;
    validate_view(route, &result, &cli.id)?;
    if result["chunked"] != true {
        return Ok(text(&result, "content")?.to_owned());
    }
    let total = result["total_bytes"]
        .as_u64()
        .filter(|size| *size <= HANDOFF_LIMIT)
        .ok_or("invalid handoff length")? as usize;
    let revision = result["revision"]
        .as_u64()
        .filter(|r| *r > 0)
        .ok_or("invalid handoff revision")?;
    let mut content = String::with_capacity(total);
    while content.len() < total {
        request["args"] = json!([
            "read-chunk",
            content.len().to_string(),
            revision.to_string()
        ]);
        let chunk = cli.exchange(&sign(&request, &route.authority)?)?;
        validate_view(route, &chunk, &cli.id)?;
        let bytes = text(&chunk, "content")?;
        if chunk["revision"] != revision
            || chunk["total_bytes"] != total
            || bytes.is_empty()
            || bytes.len() > CONTENT_CHUNK
            || content.len() + bytes.len() > total
            || chunk["next_offset"] != content.len() + bytes.len()
        {
            return Err("inconsistent handoff chunk; retry observation".into());
        }
        content.push_str(bytes);
    }
    Ok(content)
}

fn print_bytes(content: &str) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    out.write_all(content.as_bytes())
        .and_then(|_| out.flush())
        .map_err(|e| e.to_string())
}

fn output(
    route: &Route,
    cli: &Client,
    issuer: &str,
    result: &Value,
    mode: String,
) -> Result<(), String> {
    output_using(&route.id, result, &mode, &mut std::io::stdout(), || {
        file_content(route, cli, issuer, None)
    })
}

fn output_using(
    run_id: &str,
    result: &Value,
    mode: &str,
    out: &mut impl Write,
    fetch_answer: impl FnOnce() -> Result<String, String>,
) -> Result<(), String> {
    let operation = &result["operation_result"];
    // A rejected resume can leave the previous completed revision intact.
    if operation["ok"] == false {
        return Err(format!(
            "remote operation failed for retained run {run_id}; use read {run_id} manifest.json to inspect run state"
        ));
    }
    if mode == "answer" && !operation.is_null() {
        out.write_all(fetch_answer()?.as_bytes())
    } else {
        writeln!(
            out,
            "{}",
            json!({"run_id":run_id,"status":result["manifest"]["status"].as_str().unwrap_or("running"),
            "run_root":null,"handoff_path":null})
        )
    }
    .and_then(|()| out.flush())
    .map_err(|e| e.to_string())
}

fn forwarded_args(args: &[String], target: usize) -> Result<(Vec<String>, bool), String> {
    let op = args[0].as_str();
    if op == "goal" {
        let goal = cli::goal(args)?;
        let mut forwarded = vec!["goal".into(), goal.action.into()];
        forwarded.extend(goal.objective.map(str::to_owned));
        return Ok((forwarded, false));
    }
    let mut forwarded = vec![op.into()];
    let mut detach = false;
    let mut rest = cli::tokens(args.get(1..).unwrap_or_default());
    while let Some(token) = rest.next() {
        let index = token.index + 1;
        if index == target {
            continue;
        }
        if token.raw == "--store" {
            continue;
        }
        let arg = token.raw;
        if arg == "--detach" && op == "resume" {
            if detach {
                return Err("duplicate --detach".into());
            }
            detach = true;
        } else if arg == "--task-file" {
            let path = token.value.ok_or("missing --task-file")?;
            let mut bytes = Vec::new();
            File::open(path)
                .and_then(|f| f.take(LIMIT + 1).read_to_end(&mut bytes))
                .map_err(|e| format!("read local task file: {e}"))?;
            if bytes.len() as u64 > LIMIT {
                return Err("task file exceeds remote limit".into());
            }
            forwarded.extend([
                "--task".into(),
                String::from_utf8(bytes).map_err(|_| "task requires UTF-8")?,
            ]);
        } else {
            forwarded.extend(token.words.iter().cloned());
            if arg == "--" {
                forwarded.extend(
                    rest.filter(|token| token.index + 1 != target)
                        .flat_map(|token| token.words.iter().cloned()),
                );
                break;
            }
            if arg.starts_with('-') && token.flag.is_none() && token.value.is_none() {
                return Err(format!("missing {arg}"));
            }
        }
    }
    Ok((forwarded, detach))
}

fn ordinary(route: &Route, args: &[String], target: usize) -> Result<(), String> {
    let op = args[0].as_str();
    if op == "goal" {
        let context = verified_caller(args).map_err(goal_stage("local preparation"))?;
        return goal_command_using(
            route,
            args,
            &context,
            Client::exchange,
            std::io::stdout(),
            std::io::stderr(),
        );
    }
    let context = verified_caller(args)?;
    let issuer = text(&context, "caller_thread_id")?;
    if op == "path" {
        return Err(
            "remote artifacts have no local filesystem path; use read RUN_ID [RELATIVE_FILE]"
                .into(),
        );
    }
    if op == "tier" {
        return Err("remote live tier control is unsupported; resume --service-tier retains launch/resume support".into());
    }
    let (forwarded, detach) = forwarded_args(args, target)?;
    let diagnostics = SharedDiagnostics::default();
    if matches!(op, "read" | "wait") {
        if forwarded.len() > 2
            || (forwarded.len() == 2 && (op == "wait" || forwarded[1].starts_with('-')))
        {
            return Err("expected read RUN_ID [RELATIVE_FILE] or wait RUN_ID".into());
        }
        let pending = route.pending("resume", issuer)?;
        let envelope = pending.as_ref().unwrap_or(&route.envelope);
        let mut cli = route.cli(&envelope["grant"], &diagnostics)?;
        cli.negotiate(issuer, "read", false)?;
        let mut pending_accepted = false;
        let mut result = if pending.is_some() {
            let observed = cli.observe(issuer).map_err(|e| recovery_error(route, e))?;
            if observed["accepted"] == false
                && observed["status"] == "not_found"
                && observed["request_id"] == cli.id
            {
                // Ordinary observation cannot create even a previously intended
                // resume turn. Only a repeated explicit resume submits it.
                cli = route.cli(&route.envelope["grant"], &diagnostics)?;
                observe(route, &cli, &context)?
            } else {
                validate_view(route, &observed, &cli.id)?;
                pending_accepted = true;
                observed
            }
        } else {
            observe(route, &cli, &context)?
        };
        if op == "wait" {
            result = wait(route, &cli, issuer, result)?;
        }
        if forwarded.get(1).map(String::as_str) == Some("manifest.json") {
            if result["manifest"].is_null() {
                return Err("remote manifest not yet available; run ID retained".into());
            }
            println!("{}", result["manifest"]);
        } else if op == "wait" {
            write_wait_result(route, &result, &mut std::io::stdout().lock())?;
        } else {
            print_bytes(&file_content(
                route,
                &cli,
                issuer,
                forwarded.get(1).map(String::as_str),
            )?)?;
        }
        // A successful ordinary observation settles an uncertain resume for a
        // full-access caller. Tightened-policy reads remain state-write-free.
        std::io::stdout().flush().map_err(|e| e.to_string())?;
        if let Ok(fresh) = profile::load()
            && fresh["caller_thread_id"] == issuer
            && execute_policy(&fresh, issuer).is_ok()
        {
            let _lock = lock(&route.dir.join("controller.lock"))?;
            if let Some(envelope) = pending
                && pending_accepted
            {
                route.mark_delivered(&envelope["grant"])?;
            }
            if !result["control_target"].is_null() {
                route.observe_controls(issuer, &result["control_target"])?;
            }
        }
        return Ok(());
    }
    if !matches!(op, "resume" | "steer" | "interrupt") {
        return Err("unsupported remote operation".into());
    }
    if op != "interrupt" {
        execute_policy(&context, issuer)?;
    }
    let _lock = lock(&route.dir.join("controller.lock"))?;
    let initial = route.cli(&route.envelope["grant"], &diagnostics)?;
    let initial_view = initial.observe(issuer)?;
    if initial_view["accepted"] == false
        && initial_view["status"] == "not_found"
        && initial_view["request_id"] == initial.id
    {
        if op != "resume" || forwarded.len() != 1 {
            return Err("unaccepted initial run; use resume RUN_ID [--detach] without changed task/options to retry its original signed operation".into());
        }
        let mut initial = initial;
        initial.detach = detach;
        let result = reconcile_submission(route, &initial, &context, &route.envelope)?;
        drop(_lock);
        let result = if detach {
            result
        } else {
            wait(route, &initial, issuer, result)?
        };
        return output(
            route,
            &initial,
            issuer,
            &result,
            output_mode(&initial.args, "artifact")?,
        );
    }
    let pending = route.pending(op, issuer)?;
    let mut base = route.cli(&route.envelope["grant"], &diagnostics)?;
    base.args = forwarded.clone();
    base.cwd = None;
    base.detach = detach;
    base.run_request = if op == "resume" {
        Some(base.id.clone())
    } else {
        None
    };
    let mut grant = base.grant(
        if op == "resume" { "submit" } else { op },
        issuer,
        (op != "interrupt").then(|| execution(&context)).as_ref(),
    )?;
    let unfinished = match pending.as_ref() {
        Some(envelope)
            if !route.delivered(&envelope["grant"])?
                && (op == "resume" || !route.superseded(envelope)?) =>
        {
            Some(envelope)
        }
        _ => None,
    };
    let envelope = if let Some(retained) = unfinished {
        grant["request_id"] = retained["grant"]["request_id"].clone();
        grant["operation_id"] = retained["grant"]["operation_id"].clone();
        grant["target"] = retained["grant"]["target"].clone();
        if logical(&grant) != logical(&retained["grant"]) {
            return Err("uncertain operation already binds different payload/policy; use ordinary read RUN_ID manifest.json to settle it before a new operation".into());
        }
        retained.clone()
    } else {
        if op == "resume" {
            grant["request_id"] = json!(random()?);
            let metadata = base.metadata(issuer)?;
            let retained = observe(route, &base, &context)?;
            require_resume_capabilities(
                &metadata,
                &retained,
                &route.envelope["grant"],
                &base.args,
            )?;
            if retained["manifest"]["status"] == "running" {
                return Err("run is still active; use read/wait, not resume".into());
            }
        } else {
            base.negotiate(issuer, op, false)?;
            grant["operation_id"] = json!(random()?);
            grant["target"] = base.observe(issuer)?["control_target"].clone();
        }
        validate_grant(&grant)?;
        let envelope = sign(&grant, &route.authority)?;
        let path = route.dir.join(format!("pending-{op}.json"));
        lifecycle::save_json(&path, &envelope)?;
        sync_dir(&route.dir)?;
        envelope
    };
    let mut cli = route.cli(&envelope["grant"], &diagnostics)?;
    cli.detach = base.detach;
    let result = if op == "resume" {
        // Retained pending submit is observed before any possible resubmission.
        reconcile_submission(route, &cli, &context, &envelope)?
    } else {
        let receipt = cli.operation_receipt(issuer)?;
        if receipt["status"] == "not_found" {
            let mut grant = envelope["grant"].clone();
            let time = now()?;
            grant["issued_at"] = json!(time);
            grant["expires_at"] = json!(time + VALIDITY);
            cli.exchange(&sign(&grant, &route.authority)?)
                .map_err(|e| recovery_error(route, e))?
        } else {
            let intent = control_intent(&envelope["grant"]);
            if receipt["intent"] != intent || receipt["target"] != envelope["grant"]["target"] {
                return Err("retained control differs from signed intent/epoch".into());
            }
            receipt
        }
    };
    drop(_lock);
    if op == "resume" {
        let result = if cli.detach {
            result
        } else {
            wait(route, &cli, issuer, result)?
        };
        let default = result["manifest"]["output"].as_str().unwrap_or("artifact");
        output(
            route,
            &cli,
            issuer,
            &result,
            output_mode(&base.args, default)?,
        )?;
    } else {
        let native = &result["result"]["receipt"];
        if native.is_null() {
            println!("{result}");
        } else {
            println!("{native}");
        }
        std::io::stdout().flush().map_err(|e| e.to_string())?;
        if result["result"]["status"] != "acknowledged" {
            return Err("remote control outcome is unknown/failed; retained operation will not be reissued; inspect read RUN_ID manifest.json".into());
        }
    }
    let _lock = lock(&route.dir.join("controller.lock"))?;
    route.mark_delivered(&envelope["grant"])
}

// Called only after flushing the structured response to the caller.
fn acknowledge_goal(route: &Route, grant: &Value, result: &Value) -> Result<(), String> {
    validate_view(route, result, text(grant, "request_id")?)?;
    if matches!(
        result["operation_result"]["receipt"]["status"].as_str(),
        Some("accepted" | "rejected")
    ) {
        let _lock = lock(&route.dir.join("controller.lock"))?;
        route.mark_delivered(grant)?;
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum GoalRelation {
    New,
    SamePrior,
    DifferentPrior,
}

fn goal_command_using(
    route: &Route,
    args: &[String],
    context: &Value,
    exchange: impl FnMut(&Client, &Value) -> Result<Value, String>,
    mut stdout: impl Write,
    mut stderr: impl Write,
) -> Result<(), String> {
    let (result, grant, relation) = goal_using(route, args, context, exchange)?;
    let receipt = &result["operation_result"]["receipt"];
    check_goal_receipt(&route.id, &grant, receipt).map_err(goal_stage("receipt validation"))?;
    let definitive = matches!(receipt["status"].as_str(), Some("accepted" | "rejected"));
    if relation != GoalRelation::New {
        // An unavailable diagnostic stream must not suppress the stdout receipt.
        let _ = writeln!(
            stderr,
            "remote goal: {} prior request {} ({}); no new goal submitted",
            if definitive { "reconciled" } else { "observed" },
            text(&grant, "request_id")?,
            grant["args"][1].as_str().unwrap_or("goal"),
        )
        .and_then(|()| stderr.flush());
    }
    writeln!(stdout, "{result}")
        .and_then(|()| stdout.flush())
        .map_err(|e| e.to_string())?;
    acknowledge_goal(route, &grant, &result).map_err(goal_stage("local receipt acknowledgment"))?;
    if relation == GoalRelation::DifferentPrior && definitive {
        return Err(
            "requested goal was not submitted; inspect the prior receipt before issuing a new goal"
                .into(),
        );
    }
    if result["operation_result"]["ok"] == true {
        Ok(())
    } else if receipt["status"] == "rejected" {
        Err("remote goal rejected; pending slot released; inspect the structured receipt before another goal".into())
    } else {
        Err("remote goal failed or delivery remains unknown; repeat the same goal command to reconcile, never substitute a new operation".into())
    }
}

fn goal_absent(result: &Value, grant: &Value) -> bool {
    result["accepted"] == false
        && result["status"] == "not_found"
        && result["request_id"] == grant["request_id"]
}

fn goal_stage(stage: &'static str) -> impl Fn(String) -> String + Copy {
    move |error| format!("remote goal {stage}: {error}")
}

// All goals share durable submit; only the bound lifecycle operation admits work.
fn goal_using(
    route: &Route,
    args: &[String],
    context: &Value,
    mut exchange: impl FnMut(&Client, &Value) -> Result<Value, String>,
) -> Result<(Value, Value, GoalRelation), String> {
    let issuer = text(context, "caller_thread_id")?;
    execute_policy(context, issuer)?;
    if route.envelope["grant"]["issuer"] != issuer {
        return Err("remote goal unavailable to this verified owner".into());
    }
    let (forwarded, _) = forwarded_args(args, 1)?;
    let local = goal_stage("local preparation");
    let signed = |grant: Result<Value, String>| {
        sign(&grant.map_err(local)?, &route.authority).map_err(local)
    };
    let lookup = goal_stage("pending receipt lookup");
    let _lock = lock(&route.dir.join("controller.lock")).map_err(local)?;
    let diagnostics = SharedDiagnostics::default();
    let pending = match route.pending("goal", issuer).map_err(local)? {
        Some(pending) if !route.delivered(&pending["grant"]).map_err(local)? => {
            let cli = route.cli(&pending["grant"], &diagnostics).map_err(local)?;
            let request = signed(observation_grant(&cli, issuer))?;
            Some((pending, exchange(&cli, &request).map_err(lookup)?))
        }
        _ => None,
    };
    let relation = match &pending {
        None => GoalRelation::New,
        Some((pending, _)) if pending["grant"]["args"] == json!(&forwarded) => {
            GoalRelation::SamePrior
        }
        Some(_) => GoalRelation::DifferentPrior,
    };
    let (envelope, observed) = match pending {
        // A retained receipt does not depend on today's execution metadata or
        // whether the current target can admit a mutation.
        Some((pending, result)) if !goal_absent(&result, &pending["grant"]) => {
            (pending, Some(result))
        }
        pending => {
            let mut cli = route
                .cli(&route.envelope["grant"], &diagnostics)
                .map_err(local)?;
            let capability = goal_stage("capability check");
            let metadata =
                exchange(&cli, &signed(cli.capability_request(issuer))?).map_err(capability)?;
            require_capabilities(&metadata, "goal", false).map_err(capability)?;
            let original = goal_stage("original target observation");
            let retained =
                exchange(&cli, &signed(observation_grant(&cli, issuer))?).map_err(original)?;
            require_resume_capabilities(&metadata, &retained, &route.envelope["grant"], &forwarded)
                .map_err(original)?;
            validate_target(&retained["goal_target"]).map_err(original)?;
            cli.args = forwarded;
            cli.cwd = None;
            cli.run_request = Some(cli.id.clone());
            let mut grant = cli
                .grant("submit", issuer, Some(&execution(context)))
                .map_err(local)?;
            if let Some((pending, result)) = pending {
                // An absent request may be submitted only under the same signed
                // identity, execution context and target, never as a new goal.
                grant["request_id"] = pending["grant"]["request_id"].clone();
                grant["target"] = pending["grant"]["target"].clone();
                if logical(&grant) != logical(&pending["grant"]) {
                    return Err("pending goal not found remotely; request differs from the signed action/objective or execution context; no goal submitted".into());
                }
                (pending, Some(result))
            } else {
                grant["request_id"] = json!(random().map_err(local)?);
                grant["target"] = retained["goal_target"].clone();
                require_goal_target(&grant["target"], &retained).map_err(original)?;
                validate_grant(&grant).map_err(local)?;
                let envelope = signed(Ok(grant))?;
                lifecycle::save_json(&route.dir.join("pending-goal.json"), &envelope)
                    .map_err(local)?;
                sync_dir(&route.dir).map_err(local)?;
                (envelope, None)
            }
        }
    };
    let cli = route.cli(&envelope["grant"], &diagnostics).map_err(local)?;
    let mut result = match observed {
        Some(result) => result,
        None => exchange(&cli, &signed(observation_grant(&cli, issuer))?).map_err(lookup)?,
    };
    if goal_absent(&result, &envelope["grant"]) {
        // Authoritative absence allows the SAME signed operation to be delivered;
        // partial claims and unknown supervisor state never authorize replay.
        // Deliver only the same signed intent. If its target advanced, the
        // server must exclusively fence it as rejected without dispatching.
        let mut refreshed = envelope["grant"].clone();
        let time = now().map_err(local)?;
        refreshed["issued_at"] = json!(time);
        refreshed["expires_at"] = json!(time + VALIDITY);
        result = exchange(&cli, &signed(Ok(refreshed))?)
            .map_err(|e| recovery_error(route, goal_stage("submit")(e)))?;
    }
    drop(_lock);
    loop {
        validate_view(route, &result, &cli.id)?;
        if !result["operation_result"].is_null() {
            if result["operation_result"]["ok"] == true
                && result["operation_result"]["receipt"]["status"] != "accepted"
            {
                return Err(
                    "remote goal acknowledgment lacks a structured native receipt; no replay"
                        .into(),
                );
            }
            return Ok((result, envelope["grant"].clone(), relation));
        }
        if result["supervisor"] == "unknown" {
            return Err("goal supervisor startup/delivery uncertain; no replay; repeat the same goal command to inspect its retained result".into());
        }
        if crate::CANCELLED.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("goal observation disconnected; remote owner was not interrupted; repeat the same goal command".into());
        }
        std::thread::sleep(Duration::from_secs(1));
        result = exchange(&cli, &signed(observation_grant(&cli, issuer))?)
            .map_err(|e| recovery_error(route, goal_stage("supervision observation")(e)))?;
    }
}

fn observation_grant(cli: &Client, issuer: &str) -> Result<Value, String> {
    let mut grant = cli.grant("read", issuer, None)?;
    grant["args"] = json!(["goal-target"]);
    grant["run_request"] = Value::Null;
    grant["cwd"] = Value::Null;
    grant["target"] = Value::Null;
    Ok(grant)
}

#[cfg(test)]
mod tests {
    #[test]
    fn route_selection_and_forwarding_keep_option_values_literal() {
        let args = [
            "resume",
            "--inject-write",
            "--inject-design",
            "--task",
            "--output",
            "--output",
            "answer",
            "run-id",
            "--store",
            "/synthetic/store",
        ]
        .map(str::to_owned);
        let (root, target) = super::selection(&args).unwrap();
        assert_eq!(root, std::path::Path::new("/synthetic/store"));
        assert_eq!(target, 7);
        let (forwarded, detached) = super::forwarded_args(&args, target).unwrap();
        assert_eq!(forwarded, args[..7]);
        assert!(!detached);
        assert_eq!(super::output_mode(&args, "artifact").unwrap(), "answer");
        let literal =
            ["resume", "--task=--host", "--", "run-id", "--inject-write"].map(str::to_owned);
        let (forwarded, _) = super::forwarded_args(&literal, 3).unwrap();
        assert_eq!(
            forwarded,
            ["resume", "--task=--host", "--", "--inject-write"]
        );
    }

    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| (*s).into()).collect()
    }

    #[test]
    fn authorization_rejection_precedes_missing_routing_arguments() {
        for command in [
            "resume",
            "steer",
            "interrupt",
            "read",
            "path",
            "tier",
            "wait",
        ] {
            let mut args = strings(&[command]);
            let result =
                dispatch_using(&mut args, |_| Err("nested delegation is forbidden".into()));
            assert_eq!(
                result,
                Some(Err("nested delegation is forbidden".into())),
                "{command}"
            );
            assert_eq!(
                dispatch_using(&mut args, |_| Ok(())),
                Some(Err("missing RUN_ID".into())),
                "{command}"
            );
        }
    }

    struct Fixture {
        root: PathBuf,
        cli: Client,
        envelope: Value,
    }
    impl Fixture {
        fn new() -> Self {
            // Keep the native temp path: Windows canonicalization introduces a
            // verbatim prefix that external OpenSSH tools need not understand.
            let temporary = std::env::temp_dir();
            // Unix remote endpoints require physical paths, even when the
            // host exposes its temporary directory through an alias.
            #[cfg(unix)]
            let temporary = temporary.canonicalize().unwrap();
            let root = temporary.join(format!("pira-routing-{}", random().unwrap()));
            crate::private_dir(&root).unwrap();
            let authority = root.join("synthetic-key");
            assert!(
                Command::new("ssh-keygen")
                    .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                    .arg(&authority)
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(authority.is_absolute() && authority.is_file());
            write_new(
                &appended(&authority, ".owner.json"),
                &json!({"version":VERSION,"issuer":"root",
                "public":public_key(&authority).unwrap()}),
            )
            .unwrap();
            let cli = Client {
                diagnostics: SharedDiagnostics::default(),
                endpoint: json!({"host":"fixture","user":"fixture","endpoint_id":"a".repeat(64),
                    "exe":"/opt/pira_team","backend":"/opt/codex","store":"/srv/team"}),
                authority,
                state: root.clone(),
                id: "initial".into(),
                run_request: None,
                operation: None,
                cwd: Some("/srv/workspace".into()),
                detach: false,
                artifact: false,
                file: None,
                args: strings(&["run", "--task", "fixture", "--completion-gate", "done"]),
            };
            let grant = cli
                .grant(
                    "submit",
                    "root",
                    Some(&json!({"caller_thread_id":"root","approval_policy":"never",
                "sandbox_policy":{"type":"danger-full-access"}})),
                )
                .unwrap();
            let envelope = sign(&grant, &cli.authority).unwrap();
            Self {
                root,
                cli,
                envelope,
            }
        }
        fn route(&self) -> Route {
            retain_at(&self.root, &self.cli, &self.envelope).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn goal_capability_and_owner_failure_precede_submission() {
        let f = Fixture::new();
        let route = f.route();
        let context = f.envelope["grant"]["context"].clone();
        let args = strings(&["goal", &route.id, "clear"]);
        let mut reads = 0;
        let error = goal_using(&route, &args, &context, |_, envelope| {
            let grant = route.verify(envelope, "root")?;
            assert_eq!(grant["args"], json!(["capabilities"]));
            reads += 1;
            let mut metadata = capability_metadata();
            metadata["capabilities"]
                .as_array_mut()
                .unwrap()
                .retain(|v| v != "goal-control-v1");
            Ok(metadata)
        })
        .unwrap_err();
        assert!(
            error.starts_with("remote goal capability check:") && error.contains("goal-control-v1"),
            "{error}"
        );
        assert_eq!(reads, 1);
        assert!(!route.dir.join("pending-goal.json").exists());

        let mut foreign = context.clone();
        foreign["caller_thread_id"] = json!("other-root");
        assert!(
            goal_using(&route, &args, &foreign, |_, _| panic!(
                "wrong owner must not reach transport"
            ))
            .unwrap_err()
            .contains("owner")
        );
        let mut tightened = context;
        tightened["sandbox_policy"] = json!({"type":"read-only"});
        assert!(
            goal_using(&route, &args, &tightened, |_, _| panic!(
                "wrong policy must not reach transport"
            ))
            .is_err()
        );
    }

    #[test]
    fn goal_routing_preserves_signed_intent_and_reconciles_lost_ack_without_replay() {
        for (action, status) in [("pause", "completed"), ("set", "running")] {
            let f = Fixture::new();
            let route = f.route();
            let context = f.envelope["grant"]["context"].clone();
            let mut args = strings(&["goal", &route.id, action]);
            if action == "set" {
                args.extend(strings(&["--", "--host"]));
            }
            let target = json!({"revision":1,"subtree_epoch":0,"control_epoch":"owned-epoch","turn_id":"owned-turn","control_generation":11});
            let manifest = json!({"run_id":route.id,"creator_main_session_id":"root","parent_run_id":null,
                "allow_subteam":false,"status":status,"task":"retained task","completion_gate":"retained gate"});
            let original_view = json!({"accepted":true,"request_id":"initial","run_id":route.id,
                "manifest":manifest,"control_target":legacy_control_target(&target),"goal_target":target});
            let mut submitted: Option<Value> = None;
            let mut mutations = 0;
            let native = json!({"status":"accepted","operation":action});
            let mut exchange = |cli: &Client, envelope: &Value| -> Result<Value, String> {
                let grant = route.verify(envelope, "root")?;
                same_owner(&route.envelope["grant"], &grant)?;
                match grant["args"][0].as_str().unwrap() {
                    "capabilities" => Ok(capability_metadata()),
                    "goal-target" if cli.id == "initial" => Ok(original_view.clone()),
                    "goal-target" => {
                        if let Some(accepted) = &submitted {
                            assert_eq!(grant["request_id"], accepted["request_id"]);
                            Ok(
                                json!({"accepted":true,"request_id":cli.id,"run_id":route.id,"manifest":manifest,
                            "operation_result":{"ok":true,"receipt":native},"supervisor":"finished"}),
                            )
                        } else {
                            Ok(json!({"accepted":false,"status":"not_found","request_id":cli.id}))
                        }
                    }
                    "goal" => {
                        assert_eq!(grant["op"], "submit");
                        assert_eq!(grant["run_request"], "initial");
                        assert_eq!(grant["target"], target);
                        assert_eq!(grant["context"], execution(&context));
                        assert_eq!(grant["args"][1], action);
                        if action == "set" {
                            assert_eq!(grant["args"][2], "--host");
                        }
                        assert_eq!(
                            invocation(&grant, Some(&Path::new("/srv/team").join(&route.id)))?[0],
                            "goal"
                        );
                        mutations += 1;
                        submitted = Some(grant);
                        Err("synthetic lost acknowledgment".into())
                    }
                    _ => panic!("must never route a goal as ordinary resume or raw backend call"),
                }
            };
            assert!(
                goal_using(&route, &args, &context, &mut exchange)
                    .unwrap_err()
                    .contains("lost acknowledgment")
            );
            let (result, _, _) = goal_using(&route, &args, &context, &mut exchange).unwrap();
            assert_eq!(result["operation_result"]["receipt"], native);
            assert_eq!(mutations, 1);
            let pending = route.pending("goal", "root").unwrap().unwrap();
            assert!(
                !route.delivered(&pending["grant"]).unwrap(),
                "only flushed public output acknowledges delivery"
            );
            assert_eq!(pending["grant"]["target"], target);
            assert_eq!(result["manifest"], manifest);
        }
    }

    #[test]
    fn routed_output_rejects_failed_resume_before_fetch_or_write() {
        let run_id = "remote-fixture";
        let result = json!({
            "manifest":{"status":"completed","revision":1,"output":"answer"},
            "operation_result":{"ok":false,"revision":1,"error":"private backend detail"}
        });
        for mode in ["artifact", "answer"] {
            let mut stdout = Vec::new();
            let error = output_using(run_id, &result, mode, &mut stdout, || {
                panic!("failed resume must not fetch the old handoff")
            })
            .unwrap_err();
            assert!(
                stdout.is_empty(),
                "{mode} wrote {:?}",
                String::from_utf8_lossy(&stdout)
            );
            assert_eq!(
                error,
                "remote operation failed for retained run remote-fixture; use read remote-fixture manifest.json to inspect run state"
            );
        }
    }

    #[test]
    fn routed_output_preserves_delivered_answers_and_receipts() {
        let run_id = "remote-fixture";
        for status in ["completed", "incomplete", "needs_decision"] {
            let result = json!({
                "manifest":{"status":status,"revision":2},
                "operation_result":{"ok":true,"revision":2}
            });
            let mut stdout = Vec::new();
            output_using(run_id, &result, "answer", &mut stdout, || {
                Ok("résumé\nsecond line".into())
            })
            .unwrap();
            assert_eq!(stdout, "résumé\nsecond line".as_bytes(), "{status}");

            stdout.clear();
            output_using(run_id, &result, "artifact", &mut stdout, || {
                panic!("artifact mode must not fetch the handoff")
            })
            .unwrap();
            let expected = format!(
                "{{\"handoff_path\":null,\"run_id\":\"remote-fixture\",\"run_root\":null,\"status\":\"{status}\"}}\n"
            );
            assert_eq!(stdout, expected.as_bytes());
        }
    }

    #[test]
    fn routed_output_preserves_startup_receipt_without_fetch() {
        let result = json!({"supervisor":"starting","operation_result":null});
        for mode in ["artifact", "answer"] {
            let mut stdout = Vec::new();
            output_using("remote-fixture", &result, mode, &mut stdout, || {
                panic!("startup must not fetch a handoff")
            })
            .unwrap();
            assert_eq!(
                stdout,
                b"{\"handoff_path\":null,\"run_id\":\"remote-fixture\",\"run_root\":null,\"status\":\"running\"}\n"
            );
        }
    }

    #[test]
    fn routed_wait_succeeds_for_verified_worker_terminal_outcomes_but_not_bad_status_or_io() {
        let f = Fixture::new();
        let route = f.route();
        let cli = route
            .cli(&f.envelope["grant"], &SharedDiagnostics::default())
            .unwrap();
        for status in [
            "completed",
            "needs_decision",
            "incomplete",
            "interrupted",
            "failed",
            "timed_out",
        ] {
            let result = json!({"accepted":true,"run_id":route.id,"request_id":cli.id,
                "manifest":{"run_id":route.id,"creator_main_session_id":"root","parent_run_id":null,"status":status},
                "operation_result":{"ok":false,"error":"retained worker failure, not wait failure"}});
            let settled = wait_using(
                &route,
                &cli,
                result,
                crate::notifications::Acknowledgement::Durable,
                |_, _| panic!("terminal wait is observation-only"),
            )
            .unwrap();
            let mut stdout = Vec::new();
            write_wait_result(&route, &settled, &mut stdout).unwrap();
            let printed: Value = serde_json::from_slice(&stdout).unwrap();
            assert_eq!(printed["status"], status);
            assert_eq!(printed["run_id"], route.id);
            // Attached launch/resume keep their worker-failure semantics.
            assert!(output(&route, &cli, "root", &settled, "artifact".into()).is_err());
        }
        for status in [Value::Null, json!("unknown"), json!("bogus")] {
            let invalid = json!({"accepted":true,"run_id":route.id,"request_id":cli.id,
                "manifest":{"run_id":route.id,"creator_main_session_id":"root","parent_run_id":null,"status":status},
                "operation_result":{"ok":true}});
            assert!(
                wait_using(
                    &route,
                    &cli,
                    invalid.clone(),
                    crate::notifications::Acknowledgement::Durable,
                    |_, _| panic!("invalid status must fail immediately")
                )
                .is_err()
            );
            assert!(write_wait_result(&route, &invalid, &mut Vec::new()).is_err());
        }
        let mut running = json!({"accepted":true,"run_id":route.id,"request_id":cli.id,
            "manifest":{"run_id":route.id,"creator_main_session_id":"root","parent_run_id":null,"status":"running"},
            "operation_result":null});
        let error = wait_using(
            &route,
            &cli,
            running.clone(),
            crate::notifications::Acknowledgement::Durable,
            |_, _| Err("synthetic transport failure".to_owned().into()),
        )
        .unwrap_err();
        assert!(error.contains("synthetic transport failure"));
        running["manifest"]["status"] = json!("incomplete");
        running["operation_result"] = json!({"ok":false});
        struct BrokenOutput;
        impl Write for BrokenOutput {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("synthetic output failure"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(
            write_wait_result(&route, &running, &mut BrokenOutput)
                .unwrap_err()
                .contains("synthetic output failure")
        );
        struct BrokenFlush(Vec<u8>);
        impl Write for BrokenFlush {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::Error::other("synthetic flush failure"))
            }
        }
        assert!(
            write_wait_result(&route, &running, &mut BrokenFlush(Vec::new()))
                .unwrap_err()
                .contains("synthetic flush failure")
        );
    }

    #[cfg(unix)]
    #[test]
    fn absent_goal_with_advanced_target_gets_exact_server_fence_and_recovers_lost_reply() {
        let mut f = Fixture::new();
        f.cli.endpoint["store"] = json!(f.root.join("store").to_str().unwrap());
        let context = f.envelope["grant"]["context"].clone();
        let original = f.cli.grant("submit", "root", Some(&context)).unwrap();
        f.envelope = sign(&original, &f.cli.authority).unwrap();
        let route = f.route();
        let anchor = f.root.join("synthetic-signers");
        fs::write(
            &anchor,
            format!(
                "root namespaces=\"{NAMESPACE}\" {}\n",
                public_key(&f.cli.authority).unwrap()
            ),
        )
        .unwrap();
        submit_using(f.envelope.clone(), &original, &anchor, |_| Ok(())).unwrap();
        let (_, record) = owned(&original, &anchor).unwrap();
        let run = record_run(&record, &anchor).unwrap();
        lifecycle::save_json(
            &run.join("manifest.json"),
            &json!({"run_id":route.id,"creator_main_session_id":"root","parent_run_id":null,
            "revision":1,"subtree_epoch":0,"status":"running","allow_subteam":false}),
        )
        .unwrap();
        let mut endpoint = json!({"revision":1,"remote_epoch":"same-owner","turn_id":null,"control_generation":1,"goal_control":true});
        lifecycle::save_json(&run.join("control.json"), &endpoint).unwrap();
        let mut fenced: Option<Value> = None;
        let mut submissions = 0;
        let mut exchange = |_: &Client, envelope: &Value| -> Result<Value, String> {
            let grant = verify(envelope, &anchor)?;
            match grant["args"][0].as_str().unwrap() {
                "capabilities" => Ok(capability_metadata()),
                "goal-target" => {
                    if unaccepted(&grant)? {
                        endpoint["control_generation"] = json!(2); // race after original observation
                        lifecycle::save_json(&run.join("control.json"), &endpoint)?;
                        Ok(
                            json!({"accepted":false,"status":"not_found","request_id":grant["request_id"]}),
                        )
                    } else {
                        let (dir, record) = owned(&grant, &anchor)?;
                        view(&dir, &record, &grant, &anchor)
                    }
                }
                "goal" => {
                    submissions += 1;
                    let result = submit_using(envelope.clone(), &grant, &anchor, |_| {
                        panic!("stale goal fence must never spawn")
                    })?;
                    assert_eq!(result["operation_result"]["receipt"]["effect_sent"], false);
                    fenced = Some(grant);
                    Err("synthetic lost rejection fence reply".into())
                }
                _ => panic!("unexpected fake endpoint operation"),
            }
        };
        let args = strings(&["goal", &route.id, "pause"]);
        assert!(
            goal_using(&route, &args, &context, &mut exchange)
                .unwrap_err()
                .contains("lost rejection fence reply")
        );
        let (result, exact, _) = goal_using(&route, &args, &context, &mut exchange).unwrap();
        drop(exchange);
        assert_eq!(submissions, 1);
        let fenced = fenced.expect("server received the signed goal request");
        // Delivery re-signs the intent with current validity timestamps.
        // The durable receipt must still bind the same operation and target.
        assert_eq!(logical(&fenced), logical(&exact));
        assert_eq!(fenced["nonce"], exact["nonce"]);
        assert_eq!(
            exact["target"]["control_generation"], 1,
            "never retarget the immutable intent"
        );
        acknowledge_goal(&route, &exact, &result).unwrap();
        assert!(route.delivered(&exact).unwrap());
        let (dir, record) = owned(&exact, &anchor).unwrap();
        assert_eq!(
            read(&dir.join("request.json")).unwrap()["envelope"]["grant"],
            fenced
        );
        assert_eq!(
            view(&dir, &record, &json!({}), &anchor).unwrap()["operation_result"]["receipt"]["status"],
            "rejected"
        );
        let mut changed = exact.clone();
        changed["target"]["control_generation"] = json!(2);
        let changed_envelope = sign(&changed, &f.cli.authority).unwrap();
        assert!(
            submit_using(changed_envelope, &changed, &anchor, |_| panic!(
                "same ID cannot retarget"
            ))
            .unwrap_err()
            .contains("different signed payload")
        );
    }

    #[test]
    fn old_capability_endpoint_keeps_normal_reads_and_controls_but_cannot_submit_new_goals() {
        let f = Fixture::new();
        let route = f.route();
        let context = f.envelope["grant"]["context"].clone();
        let mut old_metadata = capability_metadata();
        old_metadata["capabilities"]
            .as_array_mut()
            .unwrap()
            .retain(|v| v != "goal-target-generation-v1");
        let old_view = json!({"accepted":true,"request_id":"initial","run_id":route.id,
            "manifest":{"run_id":route.id,"creator_main_session_id":"root","parent_run_id":null,"allow_subteam":false},
            "control_target":{"revision":1,"subtree_epoch":0,"control_epoch":"legacy","turn_id":null}});
        for operation in ["read", "attach", "resume", "steer", "interrupt"] {
            require_capabilities(&old_metadata, operation, false).unwrap();
        }
        validate_view(&route, &old_view, "initial").unwrap();
        require_resume_capabilities(
            &old_metadata,
            &old_view,
            &f.envelope["grant"],
            &strings(&["resume"]),
        )
        .unwrap();
        route
            .observe_controls("root", &old_view["control_target"])
            .unwrap();
        let error = goal_using(
            &route,
            &strings(&["goal", &route.id, "pause"]),
            &context,
            |_, envelope| {
                let grant = route.verify(envelope, "root")?;
                assert_eq!(grant["args"], json!(["capabilities"]));
                Ok(old_metadata.clone())
            },
        )
        .unwrap_err();
        assert!(error.contains("goal-target-generation-v1"), "{error}");
        assert!(!route.dir.join("pending-goal.json").exists());
    }

    fn retain_test_edit(route: &Route, context: &Value, target: &Value) -> Value {
        let mut pending = route.envelope["grant"].clone();
        pending["args"] = json!(["goal", "edit", "old objective"]);
        pending["request_id"] = json!("previous-goal");
        pending["run_request"] = json!("initial");
        pending["cwd"] = Value::Null;
        pending["context"] = execution(context);
        pending["target"] = target.clone();
        let envelope = sign(&pending, &route.authority).unwrap();
        write_new(&route.dir.join("pending-goal.json"), &envelope).unwrap();
        pending
    }

    #[test]
    fn goal_command_reports_prior_receipt_before_clearing_slot_and_never_sends_new_intent() {
        struct BrokenFlush;
        impl Write for BrokenFlush {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::Error::other("synthetic receipt flush failure"))
            }
        }

        for (status, objective) in [
            ("accepted", "old objective"),
            ("rejected", "old objective"),
            ("accepted", "new objective"),
            ("rejected", "new objective"),
            ("unknown", "new objective"),
        ] {
            let f = Fixture::new();
            let route = f.route();
            let mut context = f.envelope["grant"]["context"].clone();
            context["model"] = json!("old-model");
            let target = json!({"revision":1,"subtree_epoch":0,"control_epoch":"owner",
                "turn_id":null,"control_generation":1});
            let pending = retain_test_edit(&route, &context, &target);
            context["model"] = json!("new-model");
            context["permission_profile"] = json!({"type":"disabled"});

            let args = strings(&["goal", &route.id, "edit", objective]);
            let view = json!({"accepted":true,"request_id":"previous-goal","run_id":route.id,
                "manifest":null,"goal_target":null,
                "operation_result":{"ok":status == "accepted","receipt":{"status":status,
                    "operation":"goal","action":"edit","run_id":route.id,"revision":1,
                    "goal":{"objective":"old objective"}}}});
            let exchange = |cli: &Client, envelope: &Value| -> Result<Value, String> {
                let grant = route.verify(envelope, "root")?;
                assert_eq!(cli.id, "previous-goal", "no current target preflight");
                assert_eq!(grant["request_id"], "previous-goal");
                assert_eq!(grant["op"], "read", "cannot send a mutation");
                Ok(view.clone())
            };
            if status == "accepted" && objective == "old objective" {
                let error =
                    goal_command_using(&route, &args, &context, exchange, BrokenFlush, Vec::new())
                        .unwrap_err();
                assert!(error.contains("receipt flush failure"));
                assert!(!route.delivered(&pending).unwrap());
            }

            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            // A diagnostic sink is not the receipt sink. An accepted matching
            // prior result must still reach an intact stdout.
            let mut diagnostics: &mut dyn Write =
                if status == "accepted" && objective == "old objective" {
                    &mut BrokenFlush
                } else {
                    &mut stderr
                };
            let outcome = goal_command_using(
                &route,
                &args,
                &context,
                exchange,
                &mut stdout,
                &mut diagnostics,
            );
            assert_eq!(serde_json::from_slice::<Value>(&stdout).unwrap(), view);
            if status != "accepted" || objective != "old objective" {
                let notice = String::from_utf8(stderr).unwrap();
                assert!(
                    notice.contains("prior request previous-goal (edit)"),
                    "{notice}"
                );
                assert!(notice.contains("no new goal submitted"), "{notice}");
            }
            assert_eq!(route.delivered(&pending).unwrap(), status != "unknown");
            match (status, objective) {
                ("accepted", "old objective") => outcome.unwrap(),
                ("rejected", "old objective") => {
                    assert!(outcome.unwrap_err().contains("pending slot released"));
                }
                ("unknown", _) => {
                    assert!(outcome.unwrap_err().contains("delivery remains unknown"))
                }
                _ => assert!(
                    outcome
                        .unwrap_err()
                        .contains("requested goal was not submitted")
                ),
            }
        }
    }

    #[test]
    fn mismatched_legacy_goal_receipt_does_not_acknowledge_or_resubmit() {
        let f = Fixture::new();
        let route = f.route();
        let context = f.envelope["grant"]["context"].clone();
        let target = json!({"revision":1,"subtree_epoch":0,"control_epoch":"owner",
            "turn_id":null,"control_generation":1});
        let pending = retain_test_edit(&route, &context, &target);
        let pending_path = route.dir.join("pending-goal.json");
        let before = fs::read(&pending_path).unwrap();
        let args = strings(&["goal", &route.id, "edit", "old objective"]);
        let receipt = json!({"status":"accepted","operation":"goal","action":"edit",
            "run_id":route.id,"revision":1,"goal":{"objective":"old objective"}});

        for (field, wrong) in [
            ("/operation", json!("resume")),
            ("/action", json!("set")),
            ("/run_id", json!("different-run")),
            ("/goal/objective", json!("later live objective")),
        ] {
            let mut receipt = receipt.clone();
            *receipt.pointer_mut(field).unwrap() = wrong;
            let mut reads = 0;
            let mut stdout = Vec::new();
            let error = goal_command_using(
                &route,
                &args,
                &context,
                |cli, envelope| {
                    let grant = route.verify(envelope, "root")?;
                    assert_eq!(cli.id, pending["request_id"]);
                    assert_eq!(grant["request_id"], pending["request_id"]);
                    assert_eq!(grant["op"], "read", "must not submit again");
                    reads += 1;
                    Ok(
                        json!({"accepted":true,"request_id":cli.id,"run_id":route.id,
                        "operation_result":{"ok":true,"receipt":receipt}}),
                    )
                },
                &mut stdout,
                Vec::new(),
            )
            .unwrap_err();
            assert!(error.contains("receipt differs from signed request; delivery unknown"));
            assert_eq!(reads, 1);
            assert!(stdout.is_empty(), "mismatch at {field} is not a receipt");
            assert!(!route.delivered(&pending).unwrap());
            assert_eq!(fs::read(&pending_path).unwrap(), before);
        }
    }

    #[test]
    fn goal_command_dispatches_after_absence_only_for_the_exact_signed_intent() {
        for case in [
            "exact",
            "delivered",
            "objective",
            "context",
            "partial",
            "pending-enoent",
            "wrong-id",
            "unknown",
        ] {
            let f = Fixture::new();
            let route = f.route();
            let mut context = f.envelope["grant"]["context"].clone();
            let target = json!({"revision":1,"subtree_epoch":0,"control_epoch":"owner",
                "turn_id":null,"control_generation":1});
            let pending = retain_test_edit(&route, &context, &target);
            let path = route.dir.join("pending-goal.json");
            let bytes = fs::read(&path).unwrap();
            let mut objective = "old objective";
            if case == "delivered" {
                route.mark_delivered(&pending).unwrap();
                objective = "different objective";
            } else if case == "objective" {
                objective = "different objective";
            } else if case == "context" {
                context["effort"] = json!("high");
            }
            let manifest = json!({"run_id":route.id,"creator_main_session_id":"root",
                "parent_run_id":null,"allow_subteam":false,"status":"running"});
            let mut pending_reads = 0;
            let mut sends = 0;
            let result = goal_command_using(
                &route,
                &strings(&["goal", &route.id, "edit", objective]),
                &context,
                |cli, envelope| {
                    let grant = route.verify(envelope, "root")?;
                    match grant["args"][0].as_str().unwrap() {
                        "capabilities" => {
                            assert_eq!(
                                pending_reads,
                                usize::from(case != "delivered"),
                                "observe any unresolved prior request before preflight"
                            );
                            Ok(capability_metadata())
                        }
                        "goal-target" if cli.id == "initial" => Ok(json!({
                            "accepted":true,"request_id":"initial","run_id":route.id,
                            "manifest":manifest,"goal_target":target
                        })),
                        "goal-target" => {
                            if case == "delivered" {
                                assert_ne!(cli.id, "previous-goal");
                            } else {
                                assert_eq!(cli.id, "previous-goal");
                                pending_reads += 1;
                            }
                            match case {
                                "partial" => Err("synthetic partial claim".into()),
                                "pending-enoent" => {
                                    Err("No such file or directory (os error 2)".into())
                                }
                                "unknown" => Ok(json!({
                                    "accepted":true,"request_id":cli.id,"run_id":route.id,
                                    "supervisor":"unknown"
                                })),
                                _ => Ok(json!({
                                    "accepted":false,"status":"not_found",
                                    "request_id":if case == "wrong-id" { "other" } else { &cli.id }
                                })),
                            }
                        }
                        "goal" => {
                            if case == "delivered" {
                                assert_ne!(grant["request_id"], pending["request_id"]);
                                assert_eq!(grant["args"], json!(["goal", "edit", objective]));
                                assert_eq!(grant["target"], target);
                            } else {
                                assert_eq!(case, "exact");
                                assert_eq!(logical(&grant), logical(&pending));
                            }
                            sends += 1;
                            Ok(
                                json!({"accepted":true,"request_id":cli.id,"run_id":route.id,
                                "operation_result":{"ok":true,"receipt":{"status":"accepted",
                                    "operation":"goal","action":"edit","run_id":route.id,
                                    "revision":1,"goal":{"objective":objective}}}}),
                            )
                        }
                        _ => panic!("unexpected request: {grant}"),
                    }
                },
                Vec::new(),
                Vec::new(),
            );
            let submitted = matches!(case, "exact" | "delivered");
            assert_eq!(pending_reads, usize::from(case != "delivered"), "{case}");
            assert_eq!(sends, usize::from(submitted), "{case}");
            assert_eq!(route.delivered(&pending).unwrap(), submitted, "{case}");
            if case == "delivered" {
                let new = route.pending("goal", "root").unwrap().unwrap();
                assert_ne!(new["grant"]["request_id"], pending["request_id"]);
                assert!(route.delivered(&new["grant"]).unwrap());
            } else {
                assert_eq!(fs::read(&path).unwrap(), bytes, "{case}");
            }
            if submitted {
                result.unwrap();
            } else {
                let expected = match case {
                    "objective" | "context" => "differs from the signed action/objective",
                    "partial" => "synthetic partial claim",
                    "pending-enoent" => {
                        "remote goal pending receipt lookup: No such file or directory (os error 2)"
                    }
                    "wrong-id" => "differs from retained run/request identity",
                    _ => "startup/delivery uncertain",
                };
                let error = result.unwrap_err();
                assert!(error.contains(expected), "{case}: {error}");
            }
        }
    }

    #[test]
    fn goal_selection_and_forwarding_share_literal_boundary() {
        let args = strings(&[
            "goal",
            "--store",
            "/local/store",
            "@label",
            "set",
            "--",
            "--store",
        ]);
        let (root, target) = selection(&args).unwrap();
        assert_eq!(root, Path::new("/local/store"));
        assert_eq!(args[target], "@label");
        assert_eq!(
            forwarded_args(&args, target).unwrap(),
            (strings(&["goal", "set", "--store"]), false)
        );
        assert!(!has_host(&strings(&["goal", "run", "set", "--", "--host"])));
    }

    #[test]
    fn pending_goal_keeps_generation_across_active_and_revised_reconciliation() {
        for (generation, revision, accepted) in [
            (None, 1, false),
            (Some(3), 1, false),
            (Some(3), 2, false),
            (None, 2, true),
            (Some(3), 2, true),
        ] {
            let f = Fixture::new();
            let route = f.route();
            let context = f.envelope["grant"]["context"].clone();
            let mut old_target = json!({"revision":1,"subtree_epoch":0,"control_epoch":"owned-epoch","turn_id":null});
            if let Some(generation) = generation {
                old_target["control_generation"] = json!(generation);
            }
            let current_target = json!({"revision":revision,"subtree_epoch":0,"control_epoch":"owned-epoch","turn_id":null,"control_generation":4});
            let mut pending = f.envelope["grant"].clone();
            pending["args"] = json!(["goal", "pause"]);
            pending["request_id"] = json!("pending-goal");
            pending["run_request"] = json!("initial");
            pending["cwd"] = Value::Null;
            pending["target"] = old_target;
            pending["context"] = execution(&context);
            let envelope = sign(&pending, &route.authority).unwrap();
            write_new(&route.dir.join("pending-goal.json"), &envelope).unwrap();
            let original_bytes = fs::read(route.dir.join("pending-goal.json")).unwrap();
            let manifest = json!({"run_id":route.id,"creator_main_session_id":"root","parent_run_id":null,
                "allow_subteam":false,"status":"running"});
            let outcome = goal_using(
                &route,
                &strings(&["goal", &route.id, "pause"]),
                &context,
                |cli, envelope| {
                    let grant = route.verify(envelope, "root")?;
                    match grant["args"][0].as_str().unwrap() {
                        "capabilities" => Ok(capability_metadata()),
                        "goal-target" if cli.id == "initial" => Ok(
                            json!({"accepted":true,"request_id":"initial","run_id":route.id,
                        "manifest":manifest,"control_target":legacy_control_target(&current_target),"goal_target":current_target}),
                        ),
                        "goal-target" if accepted => Ok(
                            json!({"accepted":true,"request_id":cli.id,"run_id":route.id,
                        "manifest":manifest,"operation_result":{"ok":true,"receipt":{"status":"accepted"}}}),
                        ),
                        "goal-target" => {
                            Ok(json!({"accepted":false,"status":"not_found","request_id":cli.id}))
                        }
                        "goal" if !accepted => {
                            assert_eq!(
                                logical(&grant),
                                logical(&pending),
                                "only the immutable old target can be fenced"
                            );
                            Ok(
                                json!({"accepted":true,"request_id":cli.id,"run_id":route.id,"manifest":manifest,
                                "operation_result":{"ok":false,"receipt":{"status":"rejected","effect_sent":false}}}),
                            )
                        }
                        _ => panic!("accepted controls must never submit/replay a goal"),
                    }
                },
            );
            if accepted {
                let (_, retained, _) = outcome.unwrap();
                assert_eq!(
                    retained, pending,
                    "accepted old intent is observed, never upgraded"
                );
            } else {
                let (result, retained, _) = outcome.unwrap();
                assert_eq!(retained, pending);
                assert_eq!(result["operation_result"]["receipt"]["status"], "rejected");
            }
            assert_eq!(
                fs::read(route.dir.join("pending-goal.json")).unwrap(),
                original_bytes
            );
            assert!(!route.delivered(&pending).unwrap());
        }
    }

    #[test]
    fn live_legacy_owner_is_readable_but_cannot_create_a_goal_intent() {
        let f = Fixture::new();
        let route = f.route();
        let context = f.envelope["grant"]["context"].clone();
        let target =
            json!({"revision":1,"subtree_epoch":0,"control_epoch":"old-owner","turn_id":null});
        let manifest = json!({"run_id":route.id,"creator_main_session_id":"root","parent_run_id":null,
            "allow_subteam":false,"status":"running"});
        let observed = json!({"accepted":true,"request_id":"initial","run_id":route.id,"manifest":manifest,"control_target":legacy_control_target(&target),"goal_target":target});
        validate_view(&route, &observed, "initial").unwrap();
        route.observe_controls("root", &target).unwrap();
        let error = goal_using(
            &route,
            &strings(&["goal", &route.id, "pause"]),
            &context,
            |_, envelope| {
                let grant = route.verify(envelope, "root")?;
                match grant["args"][0].as_str().unwrap() {
                    "capabilities" => Ok(capability_metadata()),
                    "goal-target" => Ok(observed.clone()),
                    _ => panic!("old owner must fail before a mutation"),
                }
            },
        )
        .unwrap_err();
        assert!(error.contains("control_generation"), "{error}");
        assert!(!route.dir.join("pending-goal.json").exists());
    }

    #[test]
    fn legacy_steer_interrupt_reconciliation_ignores_goal_only_generation() {
        for op in ["steer", "interrupt"] {
            let f = Fixture::new();
            let route = f.route();
            let mut grant = f.envelope["grant"].clone();
            grant["op"] = json!(op);
            grant["operation_id"] = json!("legacy-control");
            grant["cwd"] = Value::Null;
            grant["args"] = if op == "steer" {
                json!(["steer", "--task", "task", "--completion-gate", "gate"])
            } else {
                json!(["interrupt"])
            };
            if op == "interrupt" {
                grant["context"] = Value::Null;
            }
            grant["target"] = json!({"revision":1,"subtree_epoch":0,"control_epoch":"owned-epoch","turn_id":null});
            let envelope = sign(&grant, &route.authority).unwrap();
            write_new(&route.dir.join(format!("pending-{op}.json")), &envelope).unwrap();
            let mut current = grant["target"].clone();
            route.observe_controls("root", &current).unwrap();
            for generation in [2, 4] {
                current["control_generation"] = json!(generation);
                route.observe_controls("root", &current).unwrap();
                assert!(!route.superseded(&envelope).unwrap());
            }
            current["revision"] = json!(2);
            route.observe_controls("root", &current).unwrap();
            assert!(route.superseded(&envelope).unwrap());
            assert_eq!(route.pending(op, "root").unwrap().unwrap(), envelope);
        }
    }

    #[test]
    fn retained_search_groups_routes_bounds_batches_and_distinguishes_unavailable_from_empty() {
        let f = Fixture::new();
        let mut ids = Vec::new();
        for n in 0..12 {
            let mut grant = f.envelope["grant"].clone();
            grant["request_id"] = json!(format!("request-{n}"));
            grant["nonce"] = json!(format!("{n:064x}"));
            let envelope = sign(&grant, &f.cli.authority).unwrap();
            ids.push(retain_at(&f.root, &f.cli, &envelope).unwrap().id);
        }
        let labels = Default::default();
        let mut calls = 0;
        let remote = search_using(&f.root, "root", "input", "phrase", 10, &labels, |_, requests, _| {
            calls += 1;
            assert_eq!(requests.as_array().unwrap().len(), 12); // One server-side batch, not 12 fetches.
            let hits = ids.iter().enumerate().map(|(n,id)| json!({"run_id":id,"label":null,"revision":1,
                "revision_at":format!("2026-01-01T00:00:{n:02}.000Z"),"status":"completed","excerpt":"phrase"})).collect();
            let mut page = crate::search::page(hits, 10);
            page["errors"] = json!([]);
            Ok(page)
        }).unwrap();
        assert_eq!(calls, 1);
        assert_eq!(remote["has_more"], true);
        // The caller applies its limit only after merging both sources.
        let mut hits = remote["matches"].as_array().unwrap().clone();
        hits.push(json!({"run_id":"local-newest","revision_at":"2026-01-01T00:01:00.000Z"}));
        hits.push(json!({"run_id":"local-tie","revision_at":"2026-01-01T00:00:11.000Z"}));
        let merged = crate::search::page(hits, 10);
        assert_eq!(merged["matches"][0]["run_id"], "local-newest");
        assert_eq!(merged["matches"][1]["run_id"], "local-tie");
        assert_eq!(merged["matches"][2]["run_id"], ids[11]);
        assert_eq!(merged["has_more"], true);
        let empty = search_using(
            &f.root,
            "root",
            "input",
            "phrase",
            10,
            &labels,
            |_, _, _| Ok(json!({"matches":[],"has_more":false,"errors":[]})),
        )
        .unwrap();
        assert_eq!(empty["errors"], json!([]));
        let failed = search_using(
            &f.root,
            "root",
            "input",
            "phrase",
            10,
            &labels,
            |_, _, _| Err("private diagnostic must not escape".into()),
        )
        .unwrap();
        assert_eq!(failed["matches"], json!([]));
        assert_eq!(failed["errors"].as_array().unwrap().len(), 1);
        assert!(!failed.to_string().contains("private diagnostic"));
        let hidden = search_using(
            &f.root,
            "stranger",
            "input",
            "phrase",
            10,
            &labels,
            |_, _, _| panic!("unauthorized route must not contact an endpoint"),
        )
        .unwrap();
        assert_eq!(hidden["matches"], json!([]));
        assert_eq!(hidden["errors"], json!([]));
        let labels = [(ids[0].clone(), vec!["match".to_owned()])]
            .into_iter()
            .collect();
        let labeled = search_using(
            &f.root,
            "root",
            "label",
            "MATCH",
            10,
            &labels,
            |_, requests, _| {
                assert_eq!(requests, &json!([["request-0", "match"]]));
                Ok(json!({"matches":[],"has_more":false,"errors":[]}))
            },
        )
        .unwrap();
        assert_eq!(labeled["errors"], json!([]));
    }

    #[test]
    fn generated_identity_precedes_literal_task_terminator() {
        let local = std::env::temp_dir().join("pira-routing-local");
        let authority = local.join("synthetic");
        let mut args = strings(&[
            "run",
            "--host",
            "fixture",
            "--remote-user",
            "fixture",
            "--remote-endpoint-id",
            &"a".repeat(64),
            "--remote-exe",
            "/opt/pira_team",
            "--remote-backend",
            "/opt/codex",
            "--remote-store",
            "/srv/team",
            "--remote-cwd",
            "/srv/work",
            "--authority-key",
            authority.to_str().unwrap(),
            "--completion-gate",
            "done",
            "--",
            "--host=literal --request-id=literal",
        ]);
        set_launch_identity(&mut args, &local, "stable".into());
        let cli = Client::parse(&args, SharedDiagnostics::default()).unwrap();
        assert_eq!(cli.id, "stable");
        assert_eq!(cli.state, local.join(".remote-controller"));
        assert_eq!(cli.authority, authority);
        for option in ["--authority-key", "--remote-state"] {
            let mut relative = args.clone();
            let value = relative.iter().position(|arg| arg == option).unwrap() + 1;
            relative[value] = "relative-local-path".into();
            assert_eq!(
                Client::parse(&relative, SharedDiagnostics::default())
                    .err()
                    .as_deref(),
                Some("--remote-state and --authority-key are explicit local absolute paths"),
                "{option}"
            );
        }
        assert_eq!(
            cli.args.last().unwrap(),
            "--host=literal --request-id=literal"
        );
    }

    #[test]
    fn normal_control_forwarding_preserves_literal_option_values() {
        let args = strings(&[
            "resume",
            "id",
            "--task",
            "--detach",
            "--completion-gate",
            "--store",
            "--store",
            "/tmp/local",
        ]);
        let (forwarded, detach) = forwarded_args(&args, 1).unwrap();
        assert!(!detach);
        assert_eq!(
            forwarded,
            strings(&[
                "resume",
                "--task",
                "--detach",
                "--completion-gate",
                "--store"
            ])
        );
        let args = strings(&[
            "resume",
            "--completion-gate",
            "done",
            "--",
            "id",
            "--host literal",
        ]);
        assert_eq!(
            forwarded_args(&args, 4).unwrap().0,
            strings(&[
                "resume",
                "--completion-gate",
                "done",
                "--",
                "--host literal"
            ])
        );
    }

    #[test]
    fn local_task_file_is_materialized_before_signing_without_remote_path_authority() {
        let fixture = Fixture::new();
        let path = fixture.root.join("task");
        fs::write(&path, "literal λ\n--detach").unwrap();
        let args = strings(&[
            "steer",
            "id",
            "--task-file",
            path.to_str().unwrap(),
            "--completion-gate",
            "done",
        ]);
        let (forwarded, _) = forwarded_args(&args, 1).unwrap();
        assert_eq!(
            control_task(&forwarded).unwrap(),
            ("literal λ\n--detach".into(), Some("done".into()))
        );
    }

    #[test]
    fn durable_route_reopens_same_allocation_without_native_manifest_or_duplicate() {
        let fixture = Fixture::new();
        let route = fixture.route();
        assert_eq!(
            route.id,
            format!(
                "remote-{}",
                fixture.envelope["grant"]["nonce"].as_str().unwrap()
            )
        );
        assert!(!fixture.root.join(&route.id).exists());
        assert_eq!(fixture.route().id, route.id);
        assert_eq!(fs::read_dir(fixture.root.join(ROUTES)).unwrap().count(), 1);
        let mut changed = fixture.envelope["grant"].clone();
        changed["args"] = json!(["run", "--task", "changed"]);
        let changed = sign(&changed, &fixture.cli.authority).unwrap();
        assert!(retain_at(&fixture.root, &fixture.cli, &changed).is_err());
    }

    #[test]
    fn route_signature_and_main_scope_reject_tampering_before_transport() {
        let fixture = Fixture::new();
        let route = fixture.route();
        assert!(Route::load(&fixture.root, &route.id, "other-root").is_err());
        let path = route.dir.join("route.json");
        let mut record = read(&path).unwrap();
        record["envelope"]["grant"]["endpoint"]["host"] = json!("untrusted");
        lifecycle::save_json(&path, &record).unwrap();
        assert!(Route::load(&fixture.root, &route.id, "root").is_err());
    }

    #[test]
    fn pending_resume_and_delivery_markers_bind_exact_signed_operation() {
        let fixture = Fixture::new();
        let route = fixture.route();
        let mut grant = fixture.envelope["grant"].clone();
        grant["args"] = json!(["resume"]);
        grant["request_id"] = json!("next");
        grant["run_request"] = json!("initial");
        grant["cwd"] = Value::Null;
        let pending = sign(&grant, &fixture.cli.authority).unwrap();
        write_new(&route.dir.join("pending-resume.json"), &pending).unwrap();
        assert_eq!(route.pending("resume", "root").unwrap().unwrap(), pending);
        assert!(!route.delivered(&grant).unwrap());
        route.mark_delivered(&grant).unwrap();
        route.mark_delivered(&grant).unwrap();
        assert!(route.delivered(&grant).unwrap());
        grant["args"] = json!(["resume", "--task", "changed"]);
        assert!(route.delivered(&grant).is_err());
        grant["run_request"] = json!("another-run");
        let invalid = sign(&grant, &fixture.cli.authority).unwrap();
        lifecycle::save_json(&route.dir.join("pending-resume.json"), &invalid).unwrap();
        assert!(route.pending("resume", "root").is_err());
    }

    #[test]
    fn partial_claim_is_not_authoritative_absence_and_local_collisions_fail_closed() {
        let fixture = Fixture::new();
        let mut grant = fixture.envelope["grant"].clone();
        grant["endpoint"]["store"] = json!(fixture.root.to_str().unwrap());
        assert!(unaccepted(&grant).unwrap());
        directory(&fixture.root.join(".remote-v2")).unwrap();
        directory(&fixture.root.join(".remote-v2/initial")).unwrap();
        assert!(!unaccepted(&grant).unwrap());
        let route = fixture.route();
        crate::private_dir(&fixture.root.join(&route.id)).unwrap();
        assert!(Route::load(&fixture.root, &route.id, "root").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_route_directory_never_authorizes_endpoint_selection() {
        let fixture = Fixture::new();
        let route = fixture.route();
        let moved = fixture.root.join("retained-route");
        fs::rename(&route.dir, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &route.dir).unwrap();
        assert!(Route::load(&fixture.root, &route.id, "root").is_err());
    }

    #[test]
    fn observing_new_epoch_retires_unknown_control_without_claiming_delivery() {
        let fixture = Fixture::new();
        let route = fixture.route();
        let mut cli = route
            .cli(&fixture.envelope["grant"], &SharedDiagnostics::default())
            .unwrap();
        cli.args = strings(&["interrupt"]);
        cli.cwd = None;
        cli.operation = Some("stop".into());
        let mut grant = cli.grant("interrupt", "root", None).unwrap();
        let target = json!({"revision":1,"subtree_epoch":0,"control_epoch":"old","turn_id":"old"});
        grant["target"] = target.clone();
        let envelope = sign(&grant, &fixture.cli.authority).unwrap();
        write_new(&route.dir.join("pending-interrupt.json"), &envelope).unwrap();
        route.observe_controls("root", &target).unwrap();
        assert!(!route.superseded(&envelope).unwrap());
        let mut next = target;
        next["revision"] = json!(2);
        next["control_epoch"] = json!("new");
        route.observe_controls("root", &next).unwrap();
        assert!(route.superseded(&envelope).unwrap());
        assert!(!route.delivered(&grant).unwrap());
        assert_eq!(
            route.pending("interrupt", "root").unwrap().unwrap(),
            envelope
        );
    }
}
