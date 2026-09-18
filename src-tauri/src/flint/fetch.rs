//! WS-A: the `fetch` builtin plus `curl`/`wget` compat aliases.
//!
//! Alias flag coverage is driven by the mined corpus, not the upstream man
//! pages: the high-frequency subset translates, everything else returns a
//! steered denial naming the supported subset (I2).

use super::{
    builtins::{BuiltinContext, CommandResult},
    error::{FlintError, FlintErrorCode, Steer},
    http::{self, HttpRequest, DEFAULT_TIMEOUT_SECS, TRUNCATION_MARKER},
    io::resolve_path,
};
use std::time::Duration;

/// The supported alias surface, rendered into steered denials for anything
/// outside it.
const CURL_SUPPORTED: &str =
    "-s -S -f -L -o <file> -O -H <header> -X <method> -d/--data/--data-raw <data> -m/--max-time <secs> -I/--head -i";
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
}

impl FetchPlan {
    fn new() -> Self {
        Self {
            method: "GET".to_string(),
            url: None,
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            follow_redirects: false,
            head_only: false,
            include_headers: false,
            fail_on_http_error: false,
            output_file: None,
            remote_name_output: false,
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
        format!("{command} -u / credential flags are denied: Flint never transports plaintext credentials"),
    )
    .with_steer(
        Steer::new("policy")
            .use_instead("the Code Dweller secrets flow")
            .note("store the secret in the vault and reference it from the tool that needs it"),
    )
}

fn parse_header(raw: &str) -> Option<(String, String)> {
    let (name, value) = raw.split_once(':')?;
    Some((name.trim().to_string(), value.trim().to_string()))
}

fn parse_timeout(raw: &str, command: &str) -> Result<Duration, FlintError> {
    let seconds: f64 = raw.parse().map_err(|_| {
        FlintError::runtime(
            FlintErrorCode::ExecutionFailed,
            format!("{command}: invalid timeout value: {raw}"),
        )
    })?;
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
                if let Some(header) = parse_header(raw) {
                    plan.headers.push(header);
                }
            }
            "-d" | "--data" | "--data-raw" => {
                let raw = take_value(args, &mut index, arg, name)?;
                plan.body = Some(raw.as_bytes().to_vec());
                if !explicit_method {
                    plan.method = "POST".to_string();
                }
                if !plan
                    .headers
                    .iter()
                    .any(|(header, _)| header.eq_ignore_ascii_case("content-type"))
                {
                    plan.headers.push((
                        "Content-Type".to_string(),
                        "application/x-www-form-urlencoded".to_string(),
                    ));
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
            "-u" | "--user" => return Err(credentials_denial(name)),
            other => return Err(flag_subset_denial(name, other, supported)),
        }
        index += 1;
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
    };
    let response = match http::perform(context.host, request) {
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
    fn credential_flags_are_policy_denied() {
        let error =
            parse_plan("curl", &["-u".to_string(), "user:pass".to_string()]).unwrap_err();
        assert_eq!(error.code, FlintErrorCode::PolicyDenied);
        assert_eq!(
            error.steer.unwrap().use_instead.as_deref(),
            Some("the Code Dweller secrets flow")
        );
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
