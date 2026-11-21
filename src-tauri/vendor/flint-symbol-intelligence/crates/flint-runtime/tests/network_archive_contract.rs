use flint_runtime::{ExecutionLimits, ExecutionOutcome, ExecutionRequest, LocalHost, LocalHostOptions};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Create a Windows directory junction for a fixture.
///
/// `cmd` is resolved through COMSPEC rather than PATH: under the test
/// containment token `cmd` is not on PATH. `/d` disables cmd's Command
/// Processor AutoRun, which here defines `doskey`; doskey is unavailable, and
/// without `/d` cmd exits nonzero even when mklink succeeded. The junction is
/// then verified on disk rather than trusted from an exit status.
#[cfg(windows)]
fn create_test_junction(link: impl AsRef<str>, target: impl AsRef<str>) {
    let (link, target) = (link.as_ref(), target.as_ref());
    let comspec =
        std::env::var("COMSPEC").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".to_string());
    let output = std::process::Command::new(comspec)
        .args(["/d", "/c", "mklink", "/J", link, target])
        .output()
        .unwrap_or_else(|error| panic!("could not launch cmd to create a test junction: {error}"));
    assert!(
        output.status.success(),
        "could not create test junction {link} -> {target}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    // Verify the fixture itself: a directory junction exists, is a directory,
    // and resolves through to its target.
    let link_path = std::path::Path::new(link);
    assert!(
        link_path.is_dir(),
        "test junction {link} was not created as a directory"
    );
    assert!(
        link_path.join(".").is_dir(),
        "test junction {link} does not resolve through to {target}"
    );
}


fn request(script: String, cwd: &Path, state: &Path) -> ExecutionRequest {
    ExecutionRequest { script, cwd: cwd.into(), state_root: state.into(), environment: BTreeMap::new(), limits: ExecutionLimits::default(), correlation: BTreeMap::new() }
}

async fn serve_once(response: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 1024];
        let _ = stream.read(&mut request).await.unwrap();
        stream.write_all(&response).await.unwrap();
    });
    (format!("http://{address}/body"), server)
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut request = Vec::new();
    loop {
        let mut chunk = [0; 1024];
        let read = stream.read(&mut chunk).await.unwrap();
        assert!(read > 0, "request ended before its body");
        request.extend_from_slice(&chunk[..read]);
        if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            let header_end = end + 4;
            let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
            let length = headers.lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap_or("0").trim().parse::<usize>().unwrap();
            if request.len() >= header_end + length { return request; }
        }
    }
}

#[tokio::test]
async fn c52_fetch_sends_method_header_and_body() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/body", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_http_request(&mut stream).await;
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK").await.unwrap();
        request
    });
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();

    let result = host.runtime().execute(request(
        format!("fetch -X PATCH -H 'X-Probe: yes' -d payload {url}"),
        workspace.path(), state.path(),
    )).await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(result.stdout.retained, b"OK");
    let wire = String::from_utf8(server.await.unwrap()).unwrap();
    assert!(wire.starts_with("PATCH /body HTTP/1.1\r\n"), "{wire}");
    assert!(wire.to_ascii_lowercase().contains("\r\nx-probe: yes\r\n"), "{wire}");
    assert!(wire.to_ascii_lowercase().contains("\r\ncontent-type: application/x-www-form-urlencoded\r\n"), "{wire}");
    assert!(wire.ends_with("\r\n\r\npayload"), "{wire}");
    let evidence = result.evidence.iter().find(|event| event.kind == "fetch_response").unwrap();
    assert_eq!(evidence.fields["method"], serde_json::json!("PATCH"));
}

#[tokio::test]
async fn c52_explicit_content_type_wins_in_either_argument_order() {
    for flags in [
        "-d payload -H 'Content-Type: text/plain'",
        "-H 'Content-Type: text/plain' -d payload",
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/body", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_http_request(&mut stream).await;
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            request
        });
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let host = LocalHost::open(LocalHostOptions {
            workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
        }).await.unwrap();

        let result = host.runtime().execute(request(
            format!("fetch {flags} {url}"), workspace.path(), state.path(),
        )).await.unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{flags}: {result:?}");
        let wire = String::from_utf8(server.await.unwrap()).unwrap().to_ascii_lowercase();
        assert!(wire.starts_with("post /body http/1.1\r\n"), "{wire}");
        assert_eq!(wire.matches("\r\ncontent-type:").count(), 1, "{wire}");
        assert!(wire.contains("\r\ncontent-type: text/plain\r\n"), "{wire}");
        assert!(wire.ends_with("\r\n\r\npayload"), "{wire}");
    }
}

#[tokio::test]
async fn c52_redirects_preserve_or_rewrite_method_and_body_by_status() {
    for (redirect, final_method, final_body) in [
        ("302 Found", "GET", ""),
        ("307 Temporary Redirect", "PATCH", "payload"),
        ("308 Permanent Redirect", "PATCH", "payload"),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let start = format!("http://{}/start", listener.local_addr().unwrap());
        let status = redirect.to_string();
        let server = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            let initial = read_http_request(&mut first).await;
            first.write_all(format!(
                "HTTP/1.1 {status}\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ).as_bytes()).await.unwrap();
            drop(first);
            let (mut second, _) = listener.accept().await.unwrap();
            let final_request = read_http_request(&mut second).await;
            second.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone").await.unwrap();
            (initial, final_request)
        });
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let host = LocalHost::open(LocalHostOptions {
            workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
        }).await.unwrap();
        let result = host.runtime().execute(request(
            format!("fetch -X PATCH -d payload {start}"), workspace.path(), state.path(),
        )).await.unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{redirect}: {result:?}");
        assert_eq!(result.stdout.retained, b"done", "{redirect}");
        let (initial, final_request) = server.await.unwrap();
        let initial = String::from_utf8(initial).unwrap();
        let final_request = String::from_utf8(final_request).unwrap();
        assert!(initial.starts_with("PATCH /start HTTP/1.1\r\n"), "{redirect}: {initial}");
        assert!(initial.ends_with("\r\n\r\npayload"), "{redirect}: {initial}");
        assert!(final_request.starts_with(&format!("{final_method} /final HTTP/1.1\r\n")), "{redirect}: {final_request}");
        assert!(final_request.ends_with(&format!("\r\n\r\n{final_body}")), "{redirect}: {final_request}");
    }
}

#[tokio::test]
async fn c52_redirect_to_another_origin_drops_cookie_header() {
    let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let start = format!("http://{}/start", first.local_addr().unwrap());
    let target = format!("http://{}/final", second.local_addr().unwrap());
    let target_for_server = target.clone();
    let server = tokio::spawn(async move {
        let (mut initial_stream, _) = first.accept().await.unwrap();
        let initial = read_http_request(&mut initial_stream).await;
        initial_stream.write_all(format!(
            "HTTP/1.1 302 Found\r\nLocation: {target_for_server}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ).as_bytes()).await.unwrap();
        drop(initial_stream);
        let (mut final_stream, _) = second.accept().await.unwrap();
        let final_request = read_http_request(&mut final_stream).await;
        final_stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK").await.unwrap();
        (initial, final_request)
    });
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();

    let result = host.runtime().execute(request(
        format!("fetch -L -H 'Cookie: session=private' {start}"), workspace.path(), state.path(),
    )).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.stdout.retained, b"OK");
    let (initial, final_request) = server.await.unwrap();
    let initial = String::from_utf8(initial).unwrap().to_ascii_lowercase();
    let final_request = String::from_utf8(final_request).unwrap().to_ascii_lowercase();
    assert!(initial.contains("\r\ncookie: session=private\r\n"), "{initial}");
    assert!(!final_request.contains("\r\ncookie:"), "{final_request}");
    let evidence = result.evidence.iter().find(|event| event.kind == "fetch_response").unwrap();
    assert_eq!(evidence.fields["hops"], serde_json::json!([start, target]));
}

#[tokio::test]
async fn c52_request_timeout_is_a_shell_failure_without_output_mutation() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/stalled", listener.local_addr().unwrap());
    let (keep_open, wait) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_http_request(&mut stream).await;
        let _ = wait.await;
    });
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();
    std::fs::write(workspace.path().join("body.txt"), b"old").unwrap();

    let result = host.runtime().execute(request(
        format!("fetch -m 0.2 -o body.txt {url}"), workspace.path(), state.path(),
    )).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(7));
    assert!(String::from_utf8_lossy(&result.stderr.retained).to_ascii_lowercase().contains("timed out"), "{result:?}");
    assert_eq!(std::fs::read(workspace.path().join("body.txt")).unwrap(), b"old");
    server.abort();
    drop(keep_open);
}

#[tokio::test]
async fn c52_invalid_timeout_and_credential_headers_refuse_before_connection() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/refused", listener.local_addr().unwrap());
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();

    for (script, code, outcome) in [
        (format!("fetch -m NaN {url}"), flint_core::ErrorCode::ExecutionFailed, ExecutionOutcome::Failed),
        (format!("fetch -H invalid {url}"), flint_core::ErrorCode::ExecutionFailed, ExecutionOutcome::Failed),
        (format!("fetch -H 'Bad Name: value' {url}"), flint_core::ErrorCode::ExecutionFailed, ExecutionOutcome::Failed),
        (format!("fetch -X 'BAD METHOD' {url}"), flint_core::ErrorCode::ExecutionFailed, ExecutionOutcome::Failed),
        ("fetch -m".into(), flint_core::ErrorCode::ExecutionFailed, ExecutionOutcome::Failed),
        ("fetch -o".into(), flint_core::ErrorCode::ExecutionFailed, ExecutionOutcome::Failed),
        (format!("fetch -H 'Authorization: Bearer secret' {url}"), flint_core::ErrorCode::PolicyDenied, ExecutionOutcome::Denied),
        (format!("fetch -H 'Proxy-Authorization: secret' {url}"), flint_core::ErrorCode::PolicyDenied, ExecutionOutcome::Denied),
        (format!("fetch -m 0.05 -H 'X-Api-Key: {{{{secret:ref-0123abcd}}}}' {url}"), flint_core::ErrorCode::PolicyDenied, ExecutionOutcome::Denied),
        (format!("fetch -m 0.05 -d '{{{{secret:ref-0123abcd}}}}' {url}"), flint_core::ErrorCode::PolicyDenied, ExecutionOutcome::Denied),
        (format!("fetch -m 0.05 {url}/{{{{secret:ref-0123abcd}}}}"), flint_core::ErrorCode::PolicyDenied, ExecutionOutcome::Denied),
    ] {
        let result = host.runtime().execute(request(script.clone(), workspace.path(), state.path())).await.unwrap();
        assert_eq!(result.outcome, outcome, "{script}: {result:?}");
        assert_eq!(result.runtime_error.unwrap().code, code);
    }
    assert!(tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept()).await.is_err());
}

#[tokio::test]
async fn c52_missing_url_is_an_ordinary_shell_failure() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();

    let result = host.runtime().execute(request(
        "fetch".into(), workspace.path(), state.path(),
    )).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(1));
    assert_eq!(result.stderr.retained, b"fetch: missing URL\n");
    assert!(result.runtime_error.is_none());
}

#[tokio::test]
async fn c53_curl_and_wget_aliases_use_first_party_fetch_authority() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();
    for (command, path) in [("curl", "curl.txt"), ("wget", "wget.txt")] {
        let (url, server) = serve_once(response(
            "200 OK", &["Content-Length: 5", "Connection: close"], b"Flint",
        )).await;
        let output_flag = if command == "curl" { "-o" } else { "-O" };
        let result = host.runtime().execute(request(
            format!("{command} {output_flag} {path} {url}"), workspace.path(), state.path(),
        )).await.unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{command}: {result:?}");
        assert_eq!(result.shell_exit_code, Some(0), "{command}");
        assert!(result.stdout.retained.is_empty(), "{command}");
        assert_eq!(std::fs::read(workspace.path().join(path)).unwrap(), b"Flint", "{command}");
        assert!(!result.evidence.iter().any(|event| event.kind == "capability_resolution"), "{command}");
        let response = result.evidence.iter().find(|event| event.kind == "fetch_response").unwrap();
        assert_eq!(response.fields["command"], serde_json::json!(command));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn c53_alias_output_selection_and_http_fail_mode_match_fetch() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();
    let (base, server) = serve_once(response(
        "200 OK", &["Content-Length: 4", "Connection: close"], b"DATA",
    )).await;
    let url = base.replace("/body", "/download.bin?version=1");
    let remote = host.runtime().execute(request(
        format!("curl -O '{url}'"), workspace.path(), state.path(),
    )).await.unwrap();
    assert_eq!(remote.outcome, ExecutionOutcome::Completed, "{remote:?}");
    assert_eq!(remote.shell_exit_code, Some(0));
    assert!(remote.stdout.retained.is_empty());
    assert_eq!(std::fs::read(workspace.path().join("download.bin")).unwrap(), b"DATA");
    server.await.unwrap();

    std::fs::write(workspace.path().join("keep.txt"), b"old").unwrap();
    let (error_url, error_server) = serve_once(response(
        "404 Not Found", &["Content-Length: 7", "Connection: close"], b"missing",
    )).await;
    let failed = host.runtime().execute(request(
        format!("curl -f -o keep.txt {error_url}"), workspace.path(), state.path(),
    )).await.unwrap();
    assert_eq!(failed.outcome, ExecutionOutcome::Completed, "{failed:?}");
    assert_eq!(failed.shell_exit_code, Some(22));
    assert!(failed.stdout.retained.is_empty());
    assert!(String::from_utf8_lossy(&failed.stderr.retained).contains("curl:"));
    assert_eq!(std::fs::read(workspace.path().join("keep.txt")).unwrap(), b"old");
    assert_eq!(failed.evidence.iter().find(|event| event.kind == "fetch_response").unwrap().fields["command"],
        serde_json::json!("curl"));
    error_server.await.unwrap();

    let (wget_url, wget_server) = serve_once(response(
        "200 OK", &["Content-Length: 3", "Connection: close"], b"hey",
    )).await;
    let quiet = host.runtime().execute(request(
        format!("wget -q {wget_url}"), workspace.path(), state.path(),
    )).await.unwrap();
    assert_eq!(quiet.outcome, ExecutionOutcome::Completed, "{quiet:?}");
    assert_eq!(quiet.shell_exit_code, Some(0));
    assert_eq!(quiet.stdout.retained, b"hey");
    wget_server.await.unwrap();
}

#[tokio::test]
async fn c53_alias_flags_refuse_before_network_or_output_mutation() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/refused", listener.local_addr().unwrap());
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();
    for command in ["curl", "wget"] {
        let result = host.runtime().execute(request(
            format!("{command} --compressed -o body.txt {url}"), workspace.path(), state.path(),
        )).await.unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Failed, "{command}: {result:?}");
        let error = result.runtime_error.unwrap();
        assert_eq!(error.code, flint_core::ErrorCode::UnsupportedConstruct, "{command}");
        assert_eq!(error.steer.unwrap().kind, "flag_subset", "{command}");
    }
    let credentials = host.runtime().execute(request(
        format!("curl -u user:pass {url}"), workspace.path(), state.path(),
    )).await.unwrap();
    assert_eq!(credentials.outcome, ExecutionOutcome::Denied, "{credentials:?}");
    assert_eq!(credentials.runtime_error.unwrap().code, flint_core::ErrorCode::PolicyDenied);
    assert!(!workspace.path().join("body.txt").exists());
    assert!(tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept()).await.is_err());
}

#[tokio::test]
async fn c53_aliases_keep_owned_case_and_exe_spellings() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();
    for (command, flag, output) in [
        ("curl.exe", "-o", "curl-one.txt"),
        ("CURL.EXE", "-o", "curl-two.txt"),
        ("wget.exe", "-O", "wget-one.txt"),
        ("WGET.EXE", "-O", "wget-two.txt"),
    ] {
        let (url, server) = serve_once(response(
            "200 OK", &["Content-Length: 2", "Connection: close"], b"OK",
        )).await;
        let result = host.runtime().execute(request(
            format!("{command} {flag} {output} {url}"), workspace.path(), state.path(),
        )).await.unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{command}: {result:?}");
        assert_eq!(std::fs::read(workspace.path().join(output)).unwrap(), b"OK");
        server.await.unwrap();
    }
}

#[tokio::test]
async fn c53_xargs_alias_refuses_without_external_or_unguarded_network_dispatch() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();

    let result = host.runtime().execute(request(
        "printf x | xargs curl http://127.0.0.1:1/".into(), workspace.path(), state.path(),
    )).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Failed, "{result:?}");
    assert_eq!(result.runtime_error.unwrap().code, flint_core::ErrorCode::UnsupportedConstruct);
    assert!(!result.evidence.iter().any(|event| event.kind == "capability_resolution"));
}

#[tokio::test]
async fn c53_aliases_keep_first_party_dispatch_in_nested_positions() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();
    for script in [
        "curl {url} | cat",
        "printf '%s' \"$(curl {url})\"",
        "name=curl; $name {url}",
    ] {
        let (url, server) = serve_once(response(
            "200 OK", &["Content-Length: 1", "Connection: close"], b"X",
        )).await;
        let command = script.replace("{url}", &url);
        let result = host.runtime().execute(request(command.clone(), workspace.path(), state.path())).await.unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{command}: {result:?}");
        assert_eq!(result.stdout.retained, b"X", "{command}");
        assert!(!result.evidence.iter().any(|event| event.kind == "capability_resolution"), "{command}");
        server.await.unwrap();
    }
}

#[tokio::test]
async fn c52_head_sends_head_and_emits_headers_without_body() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/head", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 1024];
        let read = stream.read(&mut request).await.unwrap();
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nX-Probe: yes\r\nConnection: close\r\n\r\nBODY").await.unwrap();
        String::from_utf8_lossy(&request[..read]).into_owned()
    });
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();

    let result = host.runtime().execute(request(
        format!("fetch -I {url}"), workspace.path(), state.path(),
    )).await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(0));
    assert!(result.stdout.retained.is_empty());
    let headers = String::from_utf8(result.stderr.retained.clone()).unwrap();
    assert!(headers.starts_with("HTTP/1.1 200\r\n"), "{headers}");
    assert!(headers.contains("\r\nx-probe: yes\r\n"), "{headers}");
    assert!(server.await.unwrap().starts_with("HEAD /head HTTP/1.1\r\n"));
    let evidence = result.evidence.iter().find(|event| event.kind == "fetch_response").unwrap();
    assert_eq!(evidence.fields["method"], serde_json::json!("HEAD"));
    assert_eq!(evidence.fields["responseBytes"], serde_json::json!(0));
}

#[tokio::test]
async fn c52_include_and_fail_modes_route_headers_and_output() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();
    let (ok_url, ok_server) = serve_once(response(
        "200 OK", &["Content-Length: 5", "X-Case: yes", "Connection: close"], b"hello",
    )).await;
    let included = host.runtime().execute(request(
        format!("fetch -i {ok_url}"), workspace.path(), state.path(),
    )).await.unwrap();
    ok_server.await.unwrap();
    assert_eq!(included.outcome, ExecutionOutcome::Completed, "{included:?}");
    assert_eq!(included.shell_exit_code, Some(0));
    assert_eq!(included.stdout.retained, b"hello");
    let header_text = String::from_utf8(included.stderr.retained).unwrap();
    assert!(header_text.starts_with("HTTP/1.1 200\r\n"), "{header_text}");
    assert!(header_text.contains("\r\nx-case: yes\r\n"), "{header_text}");

    std::fs::write(workspace.path().join("body.txt"), b"old").unwrap();
    let (error_url, error_server) = serve_once(response(
        "404 Not Found", &["Content-Length: 7", "Connection: close"], b"missing",
    )).await;
    let failed = host.runtime().execute(request(
        format!("fetch -f -o body.txt {error_url}"), workspace.path(), state.path(),
    )).await.unwrap();
    error_server.await.unwrap();
    assert_eq!(failed.outcome, ExecutionOutcome::Completed, "{failed:?}");
    assert_eq!(failed.shell_exit_code, Some(22));
    assert!(failed.stdout.retained.is_empty());
    assert!(String::from_utf8_lossy(&failed.stderr.retained).contains("404"));
    assert_eq!(std::fs::read(workspace.path().join("body.txt")).unwrap(), b"old");
    let evidence = failed.evidence.iter().find(|event| event.kind == "fetch_response").unwrap();
    assert_eq!(evidence.fields["status"], serde_json::json!(404));
    assert_eq!(evidence.fields["responseBytes"], serde_json::json!(7));
}

async fn serve_routes(
    routes: Vec<(&'static str, Vec<u8>)>,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut paths = Vec::new();
        for (expected_path, response) in routes {
            let (mut stream, _) = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                listener.accept(),
            )
            .await
            .expect("fixture timed out waiting for the next redirect hop")
            .unwrap();
            let mut request = Vec::new();
            loop {
                let mut chunk = [0; 1024];
                let read = stream.read(&mut chunk).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let line = String::from_utf8_lossy(&request);
            let path = line.split_ascii_whitespace().nth(1).unwrap().to_string();
            assert_eq!(path, expected_path);
            paths.push(path);
            stream.write_all(&response).await.unwrap();
        }
        paths
    });
    (format!("http://{address}"), server)
}

fn response(status: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
    let mut response = format!("HTTP/1.1 {status}\r\n{}\r\n\r\n", headers.join("\r\n"))
        .into_bytes();
    response.extend_from_slice(body);
    response
}

#[tokio::test]
async fn fetch_reauthorizes_redirects_and_streams_a_bounded_body() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().await.unwrap(); let mut request = vec![0; 1024]; let read = stream.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            if request.starts_with("GET /redirect ") { stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /body\r\nContent-Length: 0\r\n\r\n").await.unwrap(); }
            else { stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nFlint").await.unwrap(); }
        }
    });
    let workspace = tempfile::tempdir().unwrap(); let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions { workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true }).await.unwrap();

    let result = host.runtime().execute(request(format!("fetch http://{address}/redirect"), workspace.path(), state.path())).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed); assert_eq!(result.stdout.retained, b"Flint"); server.await.unwrap();
}

#[tokio::test]
async fn fetch_returns_non_2xx_status_and_body_as_a_successful_http_response() {
    let (url, server) = serve_once(
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 7\r\nConnection: close\r\n\r\nmissing".to_vec(),
    )
    .await;
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request(
            format!("fetch {url}"),
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    server.await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(result.stdout.retained, b"missing");
    assert!(result.stderr.retained.is_empty());
    let response = result
        .evidence
        .iter()
        .find(|event| event.kind == "fetch_response")
        .expect("the HTTP response metadata is part of execution evidence");
    assert_eq!(response.fields["status"], serde_json::json!(404));
    assert_eq!(response.fields["responseBytes"], serde_json::json!(7));
    assert_eq!(response.fields["finalUrl"], serde_json::json!(url));
    assert_eq!(response.fields["hops"], serde_json::json!([url]));
}

#[tokio::test]
async fn fetch_preserves_http_statuses_bodies_and_duplicate_headers() {
    let cases = vec![
        (
            "200 body",
            response(
                "200 OK",
                &["Content-Length: 5", "Connection: close"],
                b"Flint",
            ),
            200,
            b"Flint".to_vec(),
        ),
        (
            "200 empty",
            response("200 OK", &["Content-Length: 0", "Connection: close"], b""),
            200,
            Vec::new(),
        ),
        (
            "204",
            response("204 No Content", &["Content-Length: 0", "Connection: close"], b""),
            204,
            Vec::new(),
        ),
        (
            "404 empty",
            response("404 Not Found", &["Connection: close"], b""),
            404,
            Vec::new(),
        ),
        (
            "malformed redirect location",
            response(
                "302 Found",
                &[
                    "Location: http://[",
                    "Content-Length: 8",
                    "Connection: close",
                ],
                b"redirect",
            ),
            302,
            b"redirect".to_vec(),
        ),
        (
            "500 body",
            response(
                "500 Internal Server Error",
                &["Content-Length: 4", "Connection: close"],
                b"oops",
            ),
            500,
            b"oops".to_vec(),
        ),
        (
            "non-UTF8 body",
            response(
                "200 OK",
                &["Content-Length: 3", "Connection: close"],
                &[0xff, 0, 0x80],
            ),
            200,
            vec![0xff, 0, 0x80],
        ),
        (
            "absent Content-Length",
            response("200 OK", &["Connection: close"], b"eof body"),
            200,
            b"eof body".to_vec(),
        ),
    ];
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    for (label, wire_response, status, body) in cases {
        let (url, server) = serve_once(wire_response).await;
        let result = host
            .runtime()
            .execute(request(
                format!("fetch {url}"),
                workspace.path(),
                state.path(),
            ))
            .await
            .unwrap();
        server.await.unwrap();

        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{label}: {result:?}");
        assert_eq!(result.shell_exit_code, Some(0), "{label}");
        assert_eq!(result.stdout.retained, body, "{label}");
        assert!(result.stderr.retained.is_empty(), "{label}");
        let evidence = result
            .evidence
            .iter()
            .find(|event| event.kind == "fetch_response")
            .expect("response metadata");
        assert_eq!(evidence.fields["status"], serde_json::json!(status), "{label}");
        assert_eq!(
            evidence.fields["responseBytes"],
            serde_json::json!(body.len()),
            "{label}"
        );
        assert_eq!(evidence.fields["truncated"], serde_json::json!(false), "{label}");
    }

    let (url, server) = serve_once(response(
        "200 OK",
        &[
            "Set-Cookie: first=1",
            "Set-Cookie: second=2",
            "Content-Length: 0",
            "Connection: close",
        ],
        b"",
    ))
    .await;
    let result = host
        .runtime()
        .execute(request(
            format!("fetch {url}"),
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    server.await.unwrap();
    let headers = result
        .evidence
        .iter()
        .find(|event| event.kind == "fetch_response")
        .unwrap()
        .fields["headers"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        headers
            .iter()
            .filter(|header| header[0] == "set-cookie")
            .count(),
        2
    );
}

#[tokio::test]
async fn fetch_writes_non_2xx_body_to_the_authorized_output_file() {
    let (url, server) = serve_once(
        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 7\r\nConnection: close\r\n\r\nfailure".to_vec(),
    )
    .await;
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request(
            format!("fetch -o body.txt {url}"),
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    server.await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(0));
    assert!(result.stdout.retained.is_empty());
    assert!(result.stderr.retained.is_empty());
    assert_eq!(std::fs::read(workspace.path().join("body.txt")).unwrap(), b"failure");
}

#[tokio::test]
async fn fetch_follows_supported_redirect_statuses_and_records_every_hop() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    for status in [
        "301 Moved Permanently",
        "302 Found",
        "307 Temporary Redirect",
        "308 Permanent Redirect",
    ] {
        let redirect = response(
            status,
            &["Location: /final", "Content-Length: 0", "Connection: close"],
            b"",
        );
        let (base, server) = serve_routes(vec![
            ("/start", redirect),
            (
                "/final",
                response(
                    "200 OK",
                    &["Content-Length: 5", "Connection: close"],
                    b"Flint",
                ),
            ),
        ])
        .await;
        let initial = format!("{base}/start");
        let final_url = format!("{base}/final");
        let result = host
            .runtime()
            .execute(request(
                format!("fetch {initial}"),
                workspace.path(),
                state.path(),
            ))
            .await
            .unwrap();
        let paths = server.await.unwrap();

        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{status}: {result:?}");
        assert_eq!(result.shell_exit_code, Some(0), "{status}");
        assert_eq!(result.stdout.retained, b"Flint", "{status}");
        assert_eq!(paths, vec!["/start", "/final"], "{status}");
        let evidence = result
            .evidence
            .iter()
            .find(|event| event.kind == "fetch_response")
            .unwrap();
        assert_eq!(evidence.fields["status"], serde_json::json!(200), "{status}");
        assert_eq!(
            evidence.fields["hops"],
            serde_json::json!([initial, final_url]),
            "{status}"
        );
    }

    let (base, server) = serve_routes(vec![
        (
            "/first",
            response(
                "301 Moved Permanently",
                &["Location: /second", "Content-Length: 0", "Connection: close"],
                b"",
            ),
        ),
        (
            "/second",
            response(
                "302 Found",
                &["Location: /final", "Content-Length: 0", "Connection: close"],
                b"",
            ),
        ),
        (
            "/final",
            response(
                "200 OK",
                &["Content-Length: 5", "Connection: close"],
                b"Flint",
            ),
        ),
    ])
    .await;
    let initial = format!("{base}/first");
    let result = host
        .runtime()
        .execute(request(
            format!("fetch {initial}"),
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(server.await.unwrap(), vec!["/first", "/second", "/final"]);
    let evidence = result
        .evidence
        .iter()
        .find(|event| event.kind == "fetch_response")
        .unwrap();
    assert_eq!(
        evidence.fields["hops"],
        serde_json::json!([
            initial,
            format!("{base}/second"),
            format!("{base}/final")
        ])
    );
}

#[tokio::test]
async fn fetch_stops_redirect_loops_at_ten_hops_with_shell_failure() {
    let redirect = response(
        "302 Found",
        &["Location: /loop", "Content-Length: 0", "Connection: close"],
        b"",
    );
    let (base, server) = serve_routes(vec![("/loop", redirect); 11]).await;
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request(
            format!("fetch -o loop.txt {base}/loop"),
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    let paths = server.await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(7));
    assert!(result.stdout.retained.is_empty());
    assert!(!result.stderr.retained.is_empty());
    assert!(!workspace.path().join("loop.txt").exists());
    assert_eq!(paths.len(), 11);
}

#[tokio::test]
async fn transport_and_truncated_body_fail_without_publishing_output() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let result = host
        .runtime()
        .execute(request(
            format!("fetch -o unavailable.txt http://{address}/"),
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(7));
    assert!(result.stdout.retained.is_empty());
    assert!(!result.stderr.retained.is_empty());
    assert!(!workspace.path().join("unavailable.txt").exists());

    std::fs::write(workspace.path().join("body.txt"), b"old").unwrap();
    let (url, server) = serve_once(
        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nshort".to_vec(),
    )
    .await;
    let result = host
        .runtime()
        .execute(request(
            format!("fetch -o body.txt {url}"),
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    server.await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(7));
    assert!(result.stdout.retained.is_empty());
    assert!(!result.stderr.retained.is_empty());
    assert_eq!(std::fs::read(workspace.path().join("body.txt")).unwrap(), b"old");
}

#[tokio::test]
async fn fetch_caps_large_output_and_marks_truncation_in_the_file() {
    const RESPONSE_CAP: usize = 4 * 1024 * 1024;
    const MARKER: &[u8] = b"\n...[Flint fetch response truncated at the configured limit]...\n";
    let body = vec![b'x'; RESPONSE_CAP + 8];
    let wire_response = response(
        "200 OK",
        &[
            &format!("Content-Length: {}", body.len()),
            "Connection: close",
        ],
        &body,
    );
    let (url, server) = serve_once(wire_response).await;
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request(
            format!("fetch -o body.txt {url}"),
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    server.await.unwrap();
    let output = std::fs::read(workspace.path().join("body.txt")).unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(0));
    assert!(result.stdout.retained.is_empty());
    assert_eq!(output.len(), RESPONSE_CAP + MARKER.len());
    assert!(output[..RESPONSE_CAP].iter().all(|byte| *byte == b'x'));
    assert!(output.ends_with(MARKER));
}

// C49: the zip/tar round trip through the filesystem broker pins the same
// entries and metadata the creation profile fixes.
#[tokio::test]
async fn zip_and_tar_round_trip_through_the_filesystem_broker() {
    let workspace = tempfile::tempdir().unwrap(); let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("source.txt"), "Flint").unwrap(); std::fs::create_dir(workspace.path().join("zip-out")).unwrap(); std::fs::create_dir(workspace.path().join("tar-out")).unwrap();
    let host = LocalHost::open(LocalHostOptions { workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true }).await.unwrap();

    let result = host.runtime().execute(request("zip bundle.zip source.txt; unzip bundle.zip -d zip-out; tar -cf bundle.tar source.txt; tar -xf bundle.tar -C tar-out; cat zip-out/source.txt tar-out/source.txt".into(), workspace.path(), state.path())).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed); assert_eq!(result.stdout.retained, b"FlintFlint");
}

#[tokio::test]
async fn unzip_accepts_overwrite_and_quiet_flags_before_archive() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("source.txt"), "Flint").unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request(
            "zip bundle.zip source.txt; unzip -o -q bundle.zip -d out; cat out/source.txt".into(),
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(result.stdout.retained, b"Flint");
    assert!(result.stderr.retained.is_empty());
}

#[tokio::test]
async fn unsafe_archive_fails_before_destination_mutation() {
    let workspace = tempfile::tempdir().unwrap(); let state = tempfile::tempdir().unwrap();
    let archive = std::fs::File::create(workspace.path().join("bad.zip")).unwrap(); let mut writer = zip::ZipWriter::new(archive);
    writer.start_file("../escaped.txt", zip::write::SimpleFileOptions::default()).unwrap(); writer.write_all(b"bad").unwrap(); writer.finish().unwrap();
    std::fs::create_dir(workspace.path().join("out")).unwrap(); std::fs::write(workspace.path().join("out/keep.txt"), "keep").unwrap();
    let host = LocalHost::open(LocalHostOptions { workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true }).await.unwrap();

    let result = host.runtime().execute(request("unzip bad.zip -d out".into(), workspace.path(), state.path())).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Failed); assert_eq!(std::fs::read_to_string(workspace.path().join("out/keep.txt")).unwrap(), "keep"); assert!(!workspace.path().join("escaped.txt").exists());
}

#[tokio::test]
async fn c48_late_structural_failure_publishes_nothing() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let archive = std::fs::File::create(workspace.path().join("late.zip")).unwrap();
    let mut writer = zip::ZipWriter::new(archive);
    let options = zip::write::SimpleFileOptions::default();
    writer.start_file("a.txt", options).unwrap();
    writer.write_all(b"a").unwrap();
    writer.start_file("b.txt", options).unwrap();
    writer.write_all(b"b").unwrap();
    writer.start_file("../escape.txt", options).unwrap();
    writer.write_all(b"bad").unwrap();
    writer.finish().unwrap();
    std::fs::create_dir(workspace.path().join("out")).unwrap();
    std::fs::write(workspace.path().join("out/unrelated.txt"), b"keep").unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();

    let result = host.runtime().execute(request(
        "unzip late.zip -d out".into(), workspace.path(), state.path(),
    )).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert!(!workspace.path().join("out/a.txt").exists());
    assert!(!workspace.path().join("out/b.txt").exists());
    assert_eq!(std::fs::read(workspace.path().join("out/unrelated.txt")).unwrap(), b"keep");
}

#[cfg(windows)]
#[tokio::test]
async fn c48_unzip_refuses_an_existing_junction_before_any_publication() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let out = workspace.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let junction = out.join("escape");
    create_test_junction(&*junction.to_string_lossy(), &*outside.path().to_string_lossy());
    let archive = std::fs::File::create(workspace.path().join("junction.zip")).unwrap();
    let mut writer = zip::ZipWriter::new(archive);
    writer.start_file("first.txt", zip::write::SimpleFileOptions::default()).unwrap();
    writer.write_all(b"first").unwrap();
    writer.start_file("escape/outside.txt", zip::write::SimpleFileOptions::default()).unwrap();
    writer.write_all(b"outside").unwrap();
    writer.finish().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    }).await.unwrap();

    let result = host.runtime().execute(request(
        "unzip junction.zip -d out".into(),
        workspace.path(),
        state.path(),
    )).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert!(!out.join("first.txt").exists());
    assert!(!outside.path().join("outside.txt").exists());
}

#[cfg(windows)]
#[tokio::test]
async fn c48_publication_failure_reports_already_published_paths() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let out = workspace.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let blocked = out.join("z-blocked.txt");
    std::fs::write(&blocked, b"old").unwrap();
    let original_permissions = std::fs::metadata(&blocked).unwrap().permissions();
    let mut permissions = original_permissions.clone();
    permissions.set_readonly(true);
    std::fs::set_permissions(&blocked, permissions).unwrap();
    let archive = std::fs::File::create(workspace.path().join("partial.zip")).unwrap();
    let mut writer = zip::ZipWriter::new(archive);
    let options = zip::write::SimpleFileOptions::default();
    writer.start_file("a-first.txt", options).unwrap();
    writer.write_all(b"first").unwrap();
    writer.start_file("z-blocked.txt", options).unwrap();
    writer.write_all(b"new").unwrap();
    writer.finish().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(), state_root: state.path().into(), noninteractive: true,
    }).await.unwrap();

    let result = host.runtime().execute(request(
        "unzip partial.zip -d out".into(), workspace.path(), state.path(),
    )).await.unwrap();

    let error = result.runtime_error.expect("read-only replacement must fail");
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(error.cleanup_complete, Some(false));
    assert_eq!(error.partial_mutations.len(), 1);
    assert_eq!(error.partial_mutations[0].file_name().unwrap(), "a-first.txt");
    assert_eq!(std::fs::read(out.join("a-first.txt")).unwrap(), b"first");
    assert_eq!(std::fs::read(&blocked).unwrap(), b"old");
    std::fs::set_permissions(&blocked, original_permissions).unwrap();
}
