//! WS-A: the `fetch` builtin plus `curl`/`wget` compat aliases.
//!
//! Alias flag coverage is driven by the mined corpus, not the upstream man
//! pages: the high-frequency subset translates, everything else returns a
//! steered denial naming the supported subset (I2).

use super::{
    builtins::{BuiltinContext, CommandResult},
    error::{FlintError, FlintErrorCode, Steer},
    http::{self, BasicAuth, HttpRequest, DEFAULT_TIMEOUT_SECS, TRUNCATION_MARKER},
    io::resolve_path,
};
use std::time::Duration;

/// The supported alias surface, rendered into steered denials for anything
/// outside it.
const CURL_SUPPORTED: &str =
    "-s -S -f -L -o <file> -O -H <header> -X <method> -d/--data/--data-raw <data> -m/--max-time <secs> -I/--head -i -u <user>:{{secret:ref-...}}";
const WGET_SUPPORTED: &str = "-q -O <file> --header <header> --timeout <secs>";
const FETCH_SUPPORTED: &str =
    "-i -I -L -f -X <method> -H <header> -d <data> -o <file> -m <secs>";

#[derive(Debug)]
struct FetchPlan {
    method: String,
    url: Option<String>,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    timeout: Duration,
    follow_redirects: bool,
    head_only: bool,
    include_headers: bool,
    fail_on_http_error: bool,
    output_file: Option<String>,
    remote_name_output: bool,
    basic_auth: Option<BasicAuth>,
}

impl FetchPlan {
    fn new() -> Self {
        Self {
            method: "GET".to_string(),
            url: None,
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            follow_redirects: true,
            head_only: false,
            include_headers: false,
            fail_on_http_error: false,
            output_file: None,
            remote_name_output: false,
            basic_auth: None,
        }
    }
}

fn flag_subset_denial(command: &str, flag: &str, supported: &str) -> FlintError {
    FlintError::runtime(
        FlintErrorCode::UnsupportedConstruct,
        format!("{command} does not support {flag} in Flint"),
    )
    .with_steer(
        Steer::new("flag_subset")
            .use_instead(format!("the supported {command} subset: {supported}"))
            .note("fetch is the full first-party HTTP surface; browser_navigate renders pages"),
    )
}

fn credentials_denial(command: &str) -> FlintError {
    FlintError::runtime(
        FlintErrorCode::PolicyDenied,
        format!("{command} -u with a plaintext password is denied: Flint never transports plaintext credentials"),
    )
    .with_steer(http::credentials_steer())
}

/// `-u user:password` is accepted only when the password is a vaulted handle;
/// the HTTP broker resolves it at send time. A plaintext password, or none
/// (curl would prompt), is refused before anything else happens.
fn parse_basic_auth(raw: &str, command: &str) -> Result<BasicAuth, FlintError> {
    let (user, password) = raw.split_once(':').ok_or_else(|| credentials_denial(command))?;
    if http::find_handles(password).is_empty() {
        return Err(credentials_denial(command));
    }
    Ok(BasicAuth {
        user: user.to_string(),
        password: password.to_string(),
    })
}

fn parse_header(raw: &str, command: &str) -> Result<(String, String), FlintError> {
    let (name, value) = raw.split_once(':').ok_or_else(|| FlintError::runtime(
        FlintErrorCode::ExecutionFailed,
        format!("{command}: -H requires Name: value"),
    ))?;
    let name = name.trim();
    let value = value.trim();
    http::validate_request_header(name, value, command)?;
    Ok((name.to_string(), value.to_string()))
}

fn parse_timeout(raw: &str, command: &str) -> Result<Duration, FlintError> {
    let seconds: f64 = raw.parse().map_err(|_| {
        FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("{command}: invalid timeout value: {raw}"),
        )
    })?;
    if !seconds.is_finite() {
        return Err(FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("{command}: invalid timeout value: {raw}"),
        ));
    }
    Ok(Duration::from_secs_f64(seconds.clamp(0.05, 300.0)))
}

fn take_value<'a>(
    args: &'a [String],
    index: &mut usize,
    flag: &str,
    command: &str,
) -> Result<&'a str, FlintError> {
    *index += 1;
    args.get(*index).map(String::as_str).ok_or_else(|| {
        FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("{command}: {flag} requires a value"),
        )
    })
}

fn parse_plan(name: &str, args: &[String]) -> Result<FetchPlan, FlintError> {
    let mut plan = FetchPlan::new();
    let supported = match name {
        "curl" => CURL_SUPPORTED,
        "wget" => WGET_SUPPORTED,
        _ => FETCH_SUPPORTED,
    };
    let mut explicit_method = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            value if !value.starts_with('-') => {
                if plan.url.is_some() {
                    return Err(FlintError::runtime(
                        FlintErrorCode::ExecutionFailed,
                        format!("{name}: only one URL per invocation is supported"),
                    ));
                }
                plan.url = Some(value.to_string());
            }
            "-s" | "-S" | "-q" | "--silent" | "--show-error" => {}
            "-f" | "--fail" => plan.fail_on_http_error = true,
            "-L" | "--location" => plan.follow_redirects = true,
            "-i" | "--include" => plan.include_headers = true,
            "-I" | "--head" => {
                plan.head_only = true;
                plan.include_headers = true;
            }
            "-X" | "--request" => {
                plan.method = take_value(args, &mut index, arg, name)?.to_ascii_uppercase();
                explicit_method = true;
            }
            "-H" | "--header" => {
                let raw = take_value(args, &mut index, arg, name)?;
                plan.headers.push(parse_header(raw, name)?);
            }
            "-d" | "--data" | "--data-raw" => {
                let raw = take_value(args, &mut index, arg, name)?;
                plan.body = Some(raw.as_bytes().to_vec());
                if !explicit_method {
                    plan.method = "POST".to_string();
                }
            }
            "-m" | "--max-time" | "--timeout" => {
                let raw = take_value(args, &mut index, arg, name)?;
                plan.timeout = parse_timeout(raw, name)?;
            }
            "-o" | "--output" => {
                plan.output_file = Some(take_value(args, &mut index, arg, name)?.to_string());
            }
            "-O" if name == "curl" => plan.remote_name_output = true,
            "-O" if name == "wget" => {
                plan.output_file = Some(take_value(args, &mut index, arg, name)?.to_string());
            }
            "-u" | "--user" if name == "curl" => {
                let raw = take_value(args, &mut index, arg, name)?;
                plan.basic_auth = Some(parse_basic_auth(raw, name)?);
            }
            "-u" | "--user" => {
                return Err(FlintError::runtime(
                    FlintErrorCode::PolicyDenied,
                    format!("{name} does not take -u; send a vaulted handle in a header instead"),
                )
                .with_steer(http::credentials_steer()))
            }
            other => return Err(flag_subset_denial(name, other, supported)),
        }
        index += 1;
    }
    if plan.body.is_some()
        && !plan.headers.iter().any(|(header, _)| header.eq_ignore_ascii_case("content-type"))
    {
        plan.headers.push((
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        ));
    }
    Ok(plan)
}

/// Filename for `curl -O`: the last URL path segment.
fn remote_name(url: &str) -> Result<String, FlintError> {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let segment = without_query
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    if segment.is_empty() || segment.contains(':') {
        return Err(FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("curl -O could not derive a filename from {url}; use -o <file>"),
        ));
    }
    Ok(segment.to_string())
}

/// Write targets this invocation will produce; the executor authorizes them
/// before the builtin runs (builtins cannot mint their own I/O authority).
pub fn output_targets(name: &str, args: &[String]) -> Vec<String> {
    let Ok(plan) = parse_plan(name, args) else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    if let Some(file) = plan.output_file {
        targets.push(file);
    }
    if plan.remote_name_output {
        if let Some(url) = plan.url {
            if let Ok(file) = remote_name(&url) {
                targets.push(file);
            }
        }
    }
    targets
}

pub fn run(
    name: &str,
    args: &[String],
    context: &mut BuiltinContext<'_>,
) -> Result<CommandResult, FlintError> {
    let plan = parse_plan(name, args)?;
    let Some(url) = plan.url.clone() else {
        return Ok(CommandResult::failure(format!("{name}: missing URL\n")));
    };
    let output_file = if let Some(file) = plan.output_file.clone() {
        Some(file)
    } else if plan.remote_name_output {
        Some(remote_name(&url)?)
    } else {
        None
    };

    let request = HttpRequest {
        method: plan.method,
        url,
        headers: plan.headers,
        body: plan.body,
        timeout: plan.timeout,
        follow_redirects: plan.follow_redirects,
        head_only: plan.head_only,
        basic_auth: plan.basic_auth,
    };
    let mut user_wait = Duration::ZERO;
    let performed = http::perform(context.host, request, &mut user_wait);
    // Time spent waiting for the user to approve a credential is not execution
    // time; the rest of the script keeps the foreground budget it had.
    context.io.exclude_user_wait(user_wait);
    let response = match performed {
        Ok(response) => response,
        Err(error) if error.code == FlintErrorCode::ExecutionFailed => {
            // Transport failure: curl's exit-7 convention keeps pipelines and
            // `||` recovery behaving instead of aborting the whole script.
            return Ok(CommandResult {
                status: 7,
                native_status: None,
                stdout: Vec::new(),
                stderr: format!("{}\n", error.message).into_bytes(),
                network: None,
            });
        }
        Err(error) => return Err(error),
    };

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if plan.include_headers {
        let mut head = format!("HTTP/1.1 {}\r\n", response.status);
        for (header, value) in &response.headers {
            head.push_str(&format!("{header}: {value}\r\n"));
        }
        head.push_str("\r\n");
        stderr.extend_from_slice(head.as_bytes());
    }

    let http_error = response.status >= 400;
    if !(plan.fail_on_http_error && http_error) {
        let mut body = response.body.clone();
        if response.truncated {
            body.extend_from_slice(TRUNCATION_MARKER.as_bytes());
        }
        if let Some(file) = &output_file {
            let path = resolve_path(context.cwd, file);
            context.io.write(&path, &body, false)?;
        } else {
            stdout = body;
        }
    }

    let status = if plan.fail_on_http_error && http_error {
        stderr.extend_from_slice(
            format!("{name}: the requested URL returned error: {}\n", response.status).as_bytes(),
        );
        22
    } else {
        0
    };
    Ok(CommandResult {
        status,
        native_status: None,
        stdout,
        stderr,
        network: Some(response.evidence),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrecognized_flags_steer_to_the_supported_subset() {
        let error = parse_plan("curl", &["--compressed".to_string()]).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::UnsupportedConstruct);
        let steer = error.steer.unwrap();
        assert_eq!(steer.kind, "flag_subset");
        assert!(steer.use_instead.unwrap().contains("-X <method>"));
    }

    #[test]
    fn fetch_follows_authorized_redirects_by_default() {
        let plan = parse_plan("fetch", &["http://127.0.0.1:1234/start".to_string()]).unwrap();
        assert!(plan.follow_redirects);
    }

    #[test]
    fn plaintext_credential_flags_are_policy_denied() {
        for (command, value) in [("curl", "user:pass"), ("curl", "user"), ("wget", "user:{{secret:ref-01}}")] {
            let error =
                parse_plan(command, &["-u".to_string(), value.to_string()]).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::PolicyDenied, "{command} -u {value}");
            // The steer names the path that exists, not a vault tool that doesn't.
            assert_eq!(
                error.steer.unwrap().use_instead.as_deref(),
                Some(http::CREDENTIAL_HANDLE_USE)
            );
        }
    }

    #[test]
    fn curl_dash_u_accepts_a_vaulted_password_handle() {
        let plan = parse_plan(
            "curl",
            &[
                "-u".to_string(),
                "client-id:{{secret:ref-0123abcd}}".to_string(),
                "https://auth.example.com/token".to_string(),
            ],
        )
        .unwrap();
        let auth = plan.basic_auth.expect("-u with a handle is a basic-auth spend");
        assert_eq!(auth.user, "client-id");
        assert_eq!(auth.password, "{{secret:ref-0123abcd}}");
    }

    #[test]
    fn curl_data_implies_post_with_form_content_type() {
        let plan = parse_plan(
            "curl",
            &["-d".to_string(), "a=1".to_string(), "http://127.0.0.1/x".to_string()],
        )
        .unwrap();
        assert_eq!(plan.method, "POST");
        assert!(plan
            .headers
            .iter()
            .any(|(name, value)| name == "Content-Type" && value.contains("urlencoded")));
    }

    #[test]
    fn c52_explicit_content_type_wins_and_bad_headers_or_timeouts_refuse() {
        let url = "http://127.0.0.1/x".to_string();
        for args in [
            vec!["-d", "payload", "-H", "Content-Type: text/plain"],
            vec!["-H", "Content-Type: text/plain", "-d", "payload"],
        ] {
            let mut argv = args.into_iter().map(str::to_string).collect::<Vec<_>>();
            argv.push(url.clone());
            let plan = parse_plan("fetch", &argv).unwrap();
            let types = plan.headers.iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .collect::<Vec<_>>();
            assert_eq!(types.len(), 1, "{argv:?}");
            assert_eq!(types[0].1, "text/plain", "{argv:?}");
        }
        for raw in ["MissingColon", "Bad Name: value", "X-Probe: bad\r\nInjected: yes"] {
            let error = parse_plan("fetch", &["-H".into(), raw.into(), url.clone()]).unwrap_err();
            assert_eq!(error.code, FlintErrorCode::ExecutionFailed, "{raw}");
        }
        let error = parse_plan("fetch", &["-m".into(), "NaN".into(), url]).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::ExecutionFailed);
    }

    #[test]
    fn wget_capital_o_takes_a_file_while_curl_uses_remote_name() {
        let wget = parse_plan(
            "wget",
            &["-O".to_string(), "out.html".to_string(), "http://127.0.0.1/x".to_string()],
        )
        .unwrap();
        assert_eq!(wget.output_file.as_deref(), Some("out.html"));

        let curl = parse_plan("curl", &["-O".to_string(), "http://127.0.0.1/dir/file.bin".to_string()])
            .unwrap();
        assert!(curl.remote_name_output);
        assert_eq!(remote_name("http://127.0.0.1/dir/file.bin").unwrap(), "file.bin");
        assert_eq!(
            output_targets("curl", &["-O".to_string(), "http://127.0.0.1/dir/file.bin".to_string()]),
            vec!["file.bin".to_string()]
        );
    }
}
