//! CLI token boundaries and explicit help; commands retain validity and authority checks.
pub(crate) mod help;

pub(crate) fn deliver_revision(
    outcome: crate::lifecycle::SettledRevision<'_>,
) -> Result<(), String> {
    use serde_json::json;
    use std::io::Write;
    let mut stdout = std::io::stdout().lock();
    let output = if outcome.output == "answer" {
        write!(stdout, "{}", outcome.content)
    } else {
        writeln!(
            stdout,
            "{}",
            json!({"status":outcome.status,"run_id":outcome.run_id,
            "run_root":outcome.run,"handoff_path":outcome.handoff_path})
        )
    };
    output
        .and_then(|()| stdout.flush())
        .map_err(|error| format!("write final output: {error}; logs: {}", outcome.logs))
}

pub(crate) struct Goal<'a> {
    pub run: &'a str,
    pub target: usize,
    pub action: &'a str,
    pub objective: Option<&'a str>,
    pub store: Option<&'a str>,
}

/// Match the canonical goal grammar, retaining literal words after `--`.
pub(crate) fn goal(args: &[String]) -> Result<Goal<'_>, String> {
    let usage = "expected goal RUN set|edit OBJECTIVE or goal RUN pause|resume|clear [--store DIR]";
    if args.first().map(String::as_str) != Some("goal") {
        return Err(usage.into());
    }
    let mut words = Vec::new();
    let mut store = None;
    let mut rest = args.iter().enumerate().skip(1);
    while let Some((index, word)) = rest.next() {
        if word == "--store" {
            let (_, dir) = rest.next().ok_or("missing --store DIR")?;
            if dir.is_empty() || store.replace(dir.as_str()).is_some() {
                return Err("--store requires one nonempty DIR, without duplicates".into());
            }
        } else if word == "--" {
            words.extend(rest.map(|(i, s)| (i, s.as_str())));
            break;
        } else if word.starts_with('-') {
            return Err("unsupported goal option; use -- before a dash-prefixed OBJECTIVE".into());
        } else {
            words.push((index, word.as_str()));
        }
    }
    let [(target, run), (_, action), tail @ ..] = words.as_slice() else {
        return Err(usage.into());
    };
    let objective = match (*action, tail) {
        ("set" | "edit", [(_, objective)])
            if !objective.trim().is_empty() && !objective.contains('\0') =>
        {
            Some(*objective)
        }
        ("pause" | "resume" | "clear", []) => None,
        _ => return Err(usage.into()),
    };
    if run.is_empty() {
        return Err(usage.into());
    }
    Ok(Goal {
        run,
        target: *target,
        action,
        objective,
        store,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Flag {
    InjectReview,
    InjectImplement,
    InjectDesign,
    InjectWrite,
    AllowSubteam,
    AllowFix,
    CodeReview,
    Detach,
    Artifact,
    Recursive,
}

impl Flag {
    fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "--inject-review" => Self::InjectReview,
            "--inject-implement" => Self::InjectImplement,
            "--inject-design" => Self::InjectDesign,
            "--inject-write" => Self::InjectWrite,
            "--allow-subteam" => Self::AllowSubteam,
            "--allow-fix" => Self::AllowFix,
            "--code-review" => Self::CodeReview,
            "--detach" => Self::Detach,
            "--artifact" => Self::Artifact,
            "-r" | "--recursive" => Self::Recursive,
            _ => return None,
        })
    }
}

pub(crate) struct Token<'a> {
    pub index: usize,
    pub raw: &'a String,
    pub name: &'a str,
    pub value: Option<&'a str>,
    pub flag: Option<Flag>,
    pub words: &'a [String],
}

/// Keep original words/indices for forwarding. Unknown dashed options consume
/// one value; consumers decide whether an option or inline spelling is valid.
pub(crate) fn tokens(args: &[String]) -> impl Iterator<Item = Token<'_>> {
    let mut index = 0;
    let mut options = true;
    std::iter::from_fn(move || {
        let start = index;
        let raw = args.get(index)?;
        index += 1;
        let (mut name, mut value, mut flag) = (raw.as_str(), None, None);
        if options && raw == "--" {
            options = false;
        } else if options && raw.starts_with('-') {
            if let Some((key, inline)) = raw.split_once('=') {
                name = key;
                value = Some(inline);
            } else if let Some(boolean) = Flag::parse(raw) {
                flag = Some(boolean);
            } else if let Some(next) = args.get(index) {
                value = Some(next.as_str());
                index += 1;
            }
        }
        Some(Token {
            index: start,
            raw,
            name,
            value,
            flag,
            words: &args[start..index],
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_actions_and_literal_objectives_have_fixed_arity() {
        for action in ["set", "edit", "pause", "resume", "clear"] {
            let mut args = vec!["goal".into(), "@bookmark".into(), action.into()];
            let objective = matches!(action, "set" | "edit").then_some("--host");
            if let Some(objective) = objective {
                args.extend(["--".into(), objective.into()]);
            }
            let parsed = goal(&args).unwrap();
            assert_eq!(
                (parsed.run, parsed.action, parsed.objective, parsed.store),
                ("@bookmark", action, objective, None)
            );
            args.splice(1..1, ["--store".into(), "/original/store".into()]);
            assert_eq!(goal(&args).unwrap().store, Some("/original/store"));
            args.push("extra".into());
            assert!(goal(&args).is_err());
        }
        for args in [
            vec!["goal"],
            vec!["goal", "run"],
            vec!["goal", "run", "get"],
            vec!["goal", "run", "set"],
            vec!["goal", "run", "edit", " "],
            vec!["goal", "run", "clear", "objective"],
            vec!["goal", "run", "pause", "--store"],
            vec!["goal", "run", "resume", "--model", "changed"],
        ] {
            assert!(goal(&args.into_iter().map(str::to_owned).collect::<Vec<_>>()).is_err());
        }
    }

    #[test]
    fn boolean_arity_and_literal_boundaries_are_shared() {
        for boolean in [
            "--inject-review",
            "--inject-implement",
            "--inject-design",
            "--inject-write",
            "--allow-subteam",
            "--allow-fix",
            "--code-review",
            "--detach",
            "--artifact",
            "-r",
            "--recursive",
        ] {
            let args = [
                boolean,
                "--task",
                "--allow-subteam",
                "--task=--host=literal",
                "--",
                "--inject-write",
                "--host=literal",
            ]
            .map(str::to_owned);
            let parsed: Vec<_> = tokens(&args).collect();
            assert_eq!(parsed.len(), 6, "{boolean}");
            assert!(parsed[0].flag.is_some());
            assert_eq!(parsed[1].value, Some("--allow-subteam"));
            assert_eq!(parsed[1].words, &args[1..3]);
            assert_eq!(parsed[2].name, "--task");
            assert_eq!(parsed[2].value, Some("--host=literal"));
            assert_eq!(parsed[3].index, 4);
            assert!(parsed[4].flag.is_none());
            assert!(parsed[5].value.is_none());
            assert_eq!(
                parsed
                    .iter()
                    .flat_map(|t| t.words.iter())
                    .collect::<Vec<_>>(),
                args.iter().collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn a_terminator_used_as_a_value_does_not_end_options() {
        let args = ["--task", "--", "--inject-write", "--task=", "--model"].map(str::to_owned);
        let parsed: Vec<_> = tokens(&args).collect();
        assert_eq!(parsed[0].value, Some("--"));
        assert_eq!(parsed[1].flag, Some(Flag::InjectWrite));
        assert_eq!(parsed[2].value, Some(""));
        assert_eq!(parsed[3].value, None);
    }
}
