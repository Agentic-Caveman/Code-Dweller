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
    "-s -S -f -L -o <file> -O -D/--dump-header <file|-> -H <header> -X <method> -d/--data/--data-raw <data> -m/--max-time <secs> -I/--head -i -w/--write-out <format> (http_code, response_code, size_download, content_type) -u <user>:{{secret:ref-...}}";
const WGET_SUPPORTED: &str = "-q -O <file> --header <header> --timeout <secs>";
const FETCH_SUPPORTED: &str =
    "-i -I -L -f -X <method> -H <header> -d <data> -o <file> -m <secs>";

#[derive(Debug)]
struct FetchPlan {
    method: String,
    explicit_method: bool,
    implicit_content_type: bool,
    url: Option<String>,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    timeout: Duration,
    follow_redirects: bool,
    head_only: bool,
    include_headers: bool,
    fail_on_http_error: bool,
    curl_silent: bool,
    curl_show_error: bool,
    output_file: Option<String>,
    dump_header: Option<String>,
    remote_name_output: bool,
    basic_auth: Option<BasicAuth>,
    write_out: Vec<WriteOutPart>,
}

impl FetchPlan {
    fn new() -> Self {
        Self {
            method: "GET".to_string(),
            explicit_method: false,
            implicit_content_type: false,
            url: None,
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            follow_redirects: true,
            head_only: false,
            include_headers: false,
            fail_on_http_error: false,
            curl_silent: false,
            curl_show_error: false,
            output_file: None,
            dump_header: None,
            remote_name_output: false,
            basic_auth: None,
            write_out: Vec::new(),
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

/// Expand curl short option clusters without interpreting option values
/// as switches. The same plan is used by the executor's write preflight.
fn curl_options(args: &[String]) -> Result<Vec<String>, FlintError> {
    let mut result = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        if arg.starts_with("--") {
            result.push(arg.clone());
            if matches!(arg.as_str(), "--request"|"--header"|"--data"|"--data-raw"|
                "--max-time"|"--timeout"|"--output"|"--user"|"--write-out"|"--dump-header") {
                if let Some(value) = args.get(i) { result.push(value.clone()); i += 1; }
            }
            continue;
        }
        if !arg.starts_with('-') || arg == "-" {
            result.push(arg.clone());
            continue;
        }
        let mut flags = arg[1..].char_indices().peekable();
        while let Some((_, flag)) = flags.next() {
            let single = format!("-{flag}");
            if "sSfLIOiq".contains(flag) {
                result.push(single);
            } else if "oHXdmuwD".contains(flag) {
                result.push(single);
                if let Some((offset, _)) = flags.peek() {
                    result.push(arg[1 + *offset..].to_string());
                } else if let Some(value) = args.get(i) {
                    result.push(value.clone());
                    i += 1;
                }
                break;
            } else {
                return Err(flag_subset_denial("curl", &single, CURL_SUPPORTED));
            }
        }
    }
    Ok(result)
}

#[derive(Debug)]
enum WriteOutPart {
    Literal(String),
    Status,
    SizeDownload,
    ContentType,
}

/// Only bounded inline formats are supported. Never interpret a format as
/// a path or a request to write a new file, execute a command, or disclose
/// unmasked request metadata. Parse before any network or filesystem effect.
fn parse_write_out(raw: &str) -> Result<Vec<WriteOutPart>, FlintError> {
    let invalid = || flag_subset_denial("curl", "write-out format (inline http_code, response_code, size_download, content_type only)", CURL_SUPPORTED);
    if raw.len() > 8192 || raw.starts_with('@') || raw.contains('\0') {
        return Err(invalid());
    }
    let mut parts = Vec::new();
    let mut literal = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '%' if chars.peek() == Some(&'%') => { chars.next(); literal.push('%'); }
            '%' if chars.peek() == Some(&'{') => {
                chars.next();
                if !literal.is_empty() { parts.push(WriteOutPart::Literal(std::mem::take(&mut literal))); }
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) if name.len() < 64 => name.push(c),
                        _ => return Err(invalid()),
                    }
                }
                parts.push(match name.as_str() {
                    "http_code"|"response_code" => WriteOutPart::Status,
                    "size_download" => WriteOutPart::SizeDownload,
                    "content_type" => WriteOutPart::ContentType,
                    _ => return Err(invalid()),
                });
            }
            // Reject curl output-routing extensions rather than treating
            // their syntax as a harmless literal.
            '%' if chars.peek() == Some(&'o') => return Err(invalid()),
            '\\' => match chars.next() {
                Some('n') => literal.push('\n'),
                Some('r') => literal.push('\r'),
                Some('t') => literal.push('\t'),
                Some(c) => { literal.push('\\'); literal.push(c); }
                None => literal.push('\\'),
            },
            c => literal.push(c),
        }
    }
    if !literal.is_empty() { parts.push(WriteOutPart::Literal(literal)); }
    Ok(parts)
}

fn render_write_out(parts: &[WriteOutPart], status: u16, size: usize, content_type: &str, text_mode: bool) -> Vec<u8> {
    let mut result = Vec::new();
    for part in parts {
        match part {
            WriteOutPart::Literal(value) => result.extend_from_slice(value.as_bytes()),
            WriteOutPart::Status => result.extend_from_slice(format!("{:03}", status).as_bytes()),
            // This is the size of the bounded, sanitized response exposed
            // by the broker, not an unbounded transfer or secret byte count.
            WriteOutPart::SizeDownload => result.extend_from_slice(size.to_string().as_bytes()),
            WriteOutPart::ContentType => {
                result.extend_from_slice(content_type.as_bytes());
            }
        }
    }
    #[cfg(windows)]
    {
        if !text_mode { return result; }
        let mut text_stream = Vec::with_capacity(result.len());
        for byte in result {
            if byte == b'\n' { text_stream.push(b'\r'); }
            text_stream.push(byte);
        }
        text_stream
    }
    #[cfg(not(windows))]
    { result }
}

fn parse_plan(name: &str, args: &[String]) -> Result<FetchPlan, FlintError> {
    let expanded;
    let args = if name == "curl" {
        expanded = curl_options(args)?;
        expanded.as_slice()
    } else { args };
    let mut plan = FetchPlan::new();
    plan.follow_redirects = name != "curl";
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
            "-s" | "--silent" if name == "curl" => plan.curl_silent = true,
            "-S" | "--show-error" if name == "curl" => plan.curl_show_error = true,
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
                plan.explicit_method = true;
            }
            "-H" | "--header" => {
                let raw = take_value(args, &mut index, arg, name)?;
                plan.headers.push(parse_header(raw, name)?);
            }
            "-d" | "--data" | "--data-raw" => {
                let raw = take_value(args, &mut index, arg, name)?;
                if name == "curl" && plan.body.is_some() {
                    let body = plan.body.as_mut().unwrap();
                    body.push(b'&');
                    body.extend_from_slice(raw.as_bytes());
                } else {
                    plan.body = Some(raw.as_bytes().to_vec());
                }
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
            "-D" | "--dump-header" if name == "curl" => {
                plan.dump_header = Some(take_value(args, &mut index, arg, name)?.to_string());
            }
            "-O" if name == "curl" => plan.remote_name_output = true,
            "-O" if name == "wget" => {
                plan.output_file = Some(take_value(args, &mut index, arg, name)?.to_string());
            }
            "-w" | "--write-out" if name == "curl" => {
                plan.write_out = parse_write_out(take_value(args, &mut index, arg, name)?)?;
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
        plan.implicit_content_type = true;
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
    let mut targets: Vec<String> = effective_output(name, &plan).ok().flatten()
        .filter(|file| !is_discard(name, file)).into_iter().collect();
    if let Some(file) = plan.dump_header {
        if file != "-" && !is_discard(name, &file) { targets.push(file); }
    }
    targets
}

fn effective_output(name: &str, plan: &FetchPlan) -> Result<Option<String>, FlintError> {
    if let Some(file) = &plan.output_file {
        return Ok(if name == "curl" && file == "-" { None } else { Some(file.clone()) });
    }
    if plan.remote_name_output {
        if let Some(url) = &plan.url {
            return remote_name(url).map(Some);
        }
    }
    Ok(None)
}

// Treat only the explicit null-device spellings as discard. All real files
// continue through the effect broker; no device path is opened.
fn is_discard(name: &str, path: &str) -> bool {
    name == "curl" && (path == "/dev/null" || (cfg!(windows) && path.eq_ignore_ascii_case("NUL")))
}

fn append_curl_head(out: &mut Vec<u8>, status: u16, version: &str, headers: &[(String,String)]) {
    let reason = http::canonical_status_reason(status);
    let first = if matches!(version, "2"|"3") {
        format!("HTTP/{version} {status}\r\n")
    } else {
        format!("HTTP/{version} {status} {reason}\r\n")
    };
    out.extend_from_slice(first.as_bytes());
    for (header,value) in headers {
        out.extend_from_slice(format!("{header}: {value}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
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
    let output_file = effective_output(name, &plan)?;
    // curl -s suppresses transfer diagnostics; -S restores them. This
    // affects only command-result stderr, never broker/policy errors.
    let report_transfer_error = name != "curl" || !plan.curl_silent || plan.curl_show_error;

    let text_mode = output_file.as_ref().is_some_and(|file| file != "-");
    let mut report = http::TransferReport::default();
    let (effective_timeout, _) = context.io.effective_timeout(Some(plan.timeout));
    let request = HttpRequest {
        method: plan.method,
        url,
        headers: plan.headers,
        body: plan.body,
        timeout: effective_timeout.unwrap_or(plan.timeout),
        follow_redirects: plan.follow_redirects,
        head_only: plan.head_only,
        basic_auth: plan.basic_auth,
    };
    let mut user_wait = Duration::ZERO;
    let performed = http::perform_reported(context.host, request, &mut user_wait,
        http::TransferOptions {
            strict_redirects: name == "curl",
            explicit_method: name == "curl" && plan.explicit_method,
            implicit_content_type: name == "curl" && plan.implicit_content_type,
        }, &mut report);
    // Time spent waiting for the user to approve a credential is not execution
    // time; the rest of the script keeps the foreground budget it had.
    context.io.exclude_user_wait(user_wait);
    context.io.assert_within_deadline_public()?;
    let response = match performed {
        Ok(response) => response,
        Err(error) if error.code == FlintErrorCode::ExecutionFailed => {
            // Transport failure: curl's exit-7 convention keeps pipelines and
            // `||` recovery behaving instead of aborting the whole script.
            let status = if name == "curl" && report.status != 0 { report.status } else { 7 };
            let diagnostic = if name == "curl" {
                format!("curl: ({status}) {}{}", error.message, if cfg!(windows) { "\r\n" } else { "\n" })
            } else { format!("{}\n", error.message) };
            return Ok(CommandResult {
                status,
                native_status: None,
                stdout: render_write_out(&plan.write_out, report.http_status, report.size, &report.content_type, text_mode),
                stderr: if report_transfer_error { diagnostic.into_bytes() } else { Vec::new() },
                network: None,
            });
        }
        Err(error) => return Err(error),
    };

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut output_headers = Vec::new();
    if name == "curl" && (plan.include_headers || plan.dump_header.is_some()) {
        // Include every completed redirect head, in hop order, using only
        // broker-masked values. Original wire case/order/reason text is not
        // available through reqwest and must not be fabricated.
        for head in &response.redirect_heads {
            append_curl_head(&mut output_headers, head.status, &head.version, &head.headers);
        }
        append_curl_head(&mut output_headers, response.status, &response.version, &response.headers);
        if let Some(file) = &plan.dump_header {
            if file == "-" {
                stdout.extend_from_slice(&output_headers);
            } else if !is_discard(name, file) {
                context.io.write(&resolve_path(context.cwd, file), &output_headers, false)?;
            }
        }
        if !plan.include_headers { output_headers.clear(); }
    } else if plan.include_headers {
        let mut head = format!("HTTP/1.1 {}\r\n", response.status);
        for (header,value) in &response.headers {
            head.push_str(&format!("{header}: {value}\r\n"));
        }
        head.push_str("\r\n");
        stderr.extend_from_slice(head.as_bytes());
    }

    let http_error = response.status >= 400;
    if !(plan.fail_on_http_error && http_error) {
        let mut body = output_headers;
        body.extend_from_slice(&response.body);
        if response.truncated {
            body.extend_from_slice(TRUNCATION_MARKER.as_bytes());
        }
        if let Some(file) = &output_file {
            if !is_discard(name, file) {
                let path = resolve_path(context.cwd, file);
                if let Err(error) = context.io.write_transfer(&path, &body) {
                    if name != "curl" || plan.dump_header.is_some() || error.mutation_operand.is_none() || !error.partial_mutations.is_empty() {
                        return Err(error);
                    }
                    if report_transfer_error {
                        stderr.extend_from_slice(format!("curl: (23) client returned ERROR on write of {} bytes{}", body.len(), if cfg!(windows) { "\r\n" } else { "\n" }).as_bytes());
                    }
                    stdout.extend(render_write_out(&plan.write_out, response.status, 0, &report.content_type, text_mode));
                    return Ok(CommandResult { status: 23, native_status: None, stdout, stderr, network: Some(response.evidence) });
                }
            }
        } else {
            stdout.extend_from_slice(&body);
        }
    }

    let status = if plan.fail_on_http_error && http_error {
        if report_transfer_error {
            if name == "curl" {
                let newline = if cfg!(windows) { "\r\n" } else { "\n" };
                stderr.extend_from_slice(format!("curl: (22) The requested URL returned error: {}{newline}", response.status).as_bytes());
            } else {
                stderr.extend_from_slice(format!("{name}: the requested URL returned error: {}\n", response.status).as_bytes());
            }
        }
        22
    } else {
        0
    };
    stdout.extend(render_write_out(&plan.write_out, response.status, if status == 22 { 0 } else { response.body.len() }, &report.content_type, text_mode));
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
    fn curl_clusters_and_writeout_share_the_preflight_plan() {
        let args = ["-sSLoout.txt", "-m3", "-w", "%{http_code} %{size_download} %{content_type}\\n", "http://127.0.0.1/x"]
            .into_iter().map(str::to_string).collect::<Vec<_>>();
        let plan = parse_plan("curl", &args).unwrap();
        assert!(plan.follow_redirects);
        assert_eq!(plan.timeout, Duration::from_secs(3));
        assert_eq!(output_targets("curl", &args), vec!["out.txt".to_string()]);
        assert!(!plan.write_out.is_empty());
        let head = parse_plan("curl", &["-sI".into(), "http://127.0.0.1/x".into()]).unwrap();
        assert!(head.head_only && head.include_headers);
        let stdout = ["-so-", "http://127.0.0.1/x"].into_iter().map(str::to_string).collect::<Vec<_>>();
        assert!(output_targets("curl", &stdout).is_empty());
        for raw in ["@secret.txt", "%{url_effective}", "%{stderr}", "%output{a}", "%{http_code"] {
            assert!(parse_write_out(raw).is_err());
        }
        assert!(parse_plan("curl", &["-sZ".into(), "http://127.0.0.1/x".into()]).is_err());
        assert!(parse_plan("curl", &["-suuser:plaintext".into(), "http://127.0.0.1/x".into()]).is_err());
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
