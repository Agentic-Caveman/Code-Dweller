//! C34-C36 owned text algorithms. Plans are produced once, before authorization.
//! Compatibility details are pinned by the literal CD public-runtime probe bank.
use super::*;

pub(super) fn unsupported(construct: String) -> FlintError {
    FlintError::new(ErrorCode::UnsupportedConstruct,
        format!("Flint does not support {construct}; rewrite using the supported batch-shell subset"))
        .construct(construct)
        .with_steer(flint_core::steer::Steer::new("unsupported_construct"))
}
fn bad_flag(name: &str, flag: &str, supported: &str) -> FlintError {
    unsupported(format!("{name} flag {flag} (supported: {supported})"))
}
pub(super) fn real_path(path: &str) -> bool { !matches!(path, "-" | "/dev/stdin" | "/dev/null") }

pub(super) fn parse_head_tail(name: &str, args: &[String]) -> Result<HeadTailPlan, FlintError> {
    let mut count = 10;
    let mut bytes_mode = false;
    let mut paths = Vec::new();
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if options && a == "--" { options = false; }
        else if options && matches!(a, "-n" | "--lines" | "-c" | "--bytes") {
            let v = args.get(i+1).ok_or_else(|| FlintError::new(ErrorCode::ParseError, "missing count"))?;
            let n = v.parse::<usize>().map_err(|_| FlintError::new(ErrorCode::ParseError, "invalid count"))?;
            // CD's observed --lines spelling consumes its operand but leaves the
            // line count at the default; this oddity is explicit, not a fallback.
            if a != "--lines" { count = n; }
            bytes_mode = matches!(a, "-c" | "--bytes");
            i += 1;
        } else if options && a.starts_with('-') && a.len()>1 && a[1..].bytes().all(|b| b.is_ascii_digit()) {
            count = a[1..].parse().map_err(|_| FlintError::new(ErrorCode::ParseError,"invalid count"))?;
        } else if options && a.starts_with('-') && a != "-" {
            return Err(bad_flag(name,a,"-n --lines -c --bytes"));
        } else { paths.push(a.to_string()); }
        i += 1;
    }
    Ok(HeadTailPlan { count, bytes_mode, paths, refusal: None })
}
pub(super) fn parse_wc(args: &[String]) -> Result<WcPlan, FlintError> {
    let (mut line,mut word,mut byte)=(false,false,false);
    let mut paths = Vec::new();
    let mut options=true;
    for a in args {
        if options && a=="--" { options=false; }
        else if options && matches!(a.as_str(),"--lines"|"--words"|"--bytes") {
            line |= a=="--lines"; word |= a=="--words"; byte |= a=="--bytes";
        } else if options && a.starts_with('-') && a!="-" {
            let flags=&a[1..];
            if flags.is_empty() || !flags.chars().all(|c| matches!(c,'l'|'w'|'c')) {
                return Err(bad_flag("wc",a,"-l --lines -w --words -c --bytes"));
            }
            line |= flags.contains('l'); word |= flags.contains('w'); byte |= flags.contains('c');
        } else { paths.push(a.clone()); }
    }
    Ok(WcPlan { line, word, byte, paths })
}
pub(super) fn parse_sort(args: &[String]) -> Result<SortPlan, FlintError> {
    let (mut reverse,mut numeric,mut unique)=(false,false,false);
    let mut paths=Vec::new(); let mut options=true;
    for a in args {
        if options && a=="--" { options=false; }
        else if options && matches!(a.as_str(),"--reverse"|"--unique"|"--numeric-sort") {
            reverse |= a=="--reverse"; unique |= a=="--unique"; numeric |= a=="--numeric-sort";
        } else if options && a.starts_with('-') && a!="-" {
            let flags=&a[1..];
            if flags.is_empty() || !flags.chars().all(|c| matches!(c,'r'|'n'|'u')) {
                return Err(bad_flag("sort",a,"-r --reverse -u --unique -n --numeric-sort"));
            }
            reverse |= flags.contains('r'); numeric |= flags.contains('n'); unique |= flags.contains('u');
        } else { paths.push(a.clone()); }
    }
    Ok(SortPlan { reverse, numeric, unique, paths, refusal: None })
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UniqPlan { pub count: bool, pub paths: Vec<String>, pub refusal: Option<String> }
pub(super) fn parse_uniq(args: &[String]) -> Result<UniqPlan, FlintError> {
    let mut count=false; let mut paths=Vec::new(); let mut options=true;
    for a in args {
        if options && a=="--" { options=false; }
        else if options && matches!(a.as_str(),"-c"|"--count") { count=true; }
        else if options && a.starts_with('-') && a!="-" {
            return Err(bad_flag("uniq",a,"-c --count"));
        } else { paths.push(a.clone()); }
    }
    Ok(UniqPlan {count,paths,refusal:None})
}
// Outer Err is a refusal (including confinement/authorization). Only an
// explicitly classified operational error can become a command diagnostic.
fn read_input(fs: &FileSystem, cwd: &Path, path: Option<&str>, input: &[u8]) -> Result<Result<Vec<u8>, OperandFailure>, FlintError> {
    match path {
        None | Some("-" | "/dev/stdin") => return Ok(Ok(input.to_vec())),
        Some("/dev/null") => return Ok(Ok(Vec::new())),
        _ => {}
    }
    let path=path.unwrap();
    let meta=match fs.metadata(cwd,Path::new(path)) {
        Ok(m)=>m,
        Err(e) if e.io_failure==Some(IoFailure::NotFound)=>return Ok(Err(OperandFailure::Missing)),
        Err(e) if e.io_failure==Some(IoFailure::PermissionDenied)=>return Ok(Err(OperandFailure::PermissionDenied)),
        Err(e) if e.io_failure==Some(IoFailure::NotADirectory)=>return Ok(Err(OperandFailure::NotADirectory)),
        Err(e)=>return Err(e),
    };
    if meta.is_dir() { return Ok(Err(OperandFailure::IsDirectory)); }
    match read_path(fs,path,cwd) {
        Ok(b)=>Ok(Ok(b)),
        Err(e) if e.io_failure.is_some()=>Ok(Err(OperandFailure::Unreadable(e.message))),
        Err(e)=>Err(e),
    }
}
pub(super) fn head_tail(name: &str, plan: &HeadTailPlan, fs: &FileSystem, cwd: &Path, input: &[u8]) -> Result<BuiltinOutput, FlintError> {
    if let Some(construct) = &plan.refusal { return Err(unsupported(construct.clone())); }
    let operand=plan.paths.first().map(|p| p.as_str()).unwrap_or("-");
    let bytes=match read_input(fs,cwd,Some(operand),input)? {
        Ok(b)=>b, Err(f)=>return Ok(operand_failure(name,operand,f,cwd)),
    };
    let out=if plan.bytes_mode {
        if name=="head" {bytes[..bytes.len().min(plan.count)].to_vec()} else {bytes[bytes.len().saturating_sub(plan.count)..].to_vec()}
    } else {
        let text=String::from_utf8_lossy(&bytes);
        let lines:Vec<_>=text.lines().collect();
        let selected=if name=="head" {&lines[..lines.len().min(plan.count)]} else {&lines[lines.len().saturating_sub(plan.count)..]};
        selected.iter().flat_map(|l| l.as_bytes().iter().copied().chain(std::iter::once(b'\n'))).collect()
    };
    Ok(output(out,0,cwd))
}
pub(super) fn wc(plan: &WcPlan, fs: &FileSystem, cwd: &Path, input: &[u8]) -> Result<BuiltinOutput, FlintError> {
    let defaults=!plan.line && !plan.word && !plan.byte;
    let flags=[plan.line||defaults,plan.word||defaults,plan.byte||defaults];
    let selected=flags.iter().filter(|f| **f).count();
    let paths:Vec<Option<&str>>=if plan.paths.is_empty(){vec![None]}else{plan.paths.iter().map(|p|Some(p.as_str())).collect()};
    let mut rows=Vec::new(); let mut totals=[0u64;3]; let mut stderr=Vec::new(); let mut status=0;
    let mut size=0u64; let mut fallback=false;
    for path in &paths {
        match read_input(fs,cwd,*path,input)? {
            Ok(b)=> {
                let counts=[b.iter().filter(|b| **b==b'\n').count() as u64,String::from_utf8_lossy(&b).split_whitespace().count() as u64,b.len() as u64];
                if path.is_none() || path.is_some_and(|p| !real_path(p)) {fallback=true;} else {size=size.saturating_add(b.len() as u64);}
                for i in 0..3 {totals[i]=totals[i].saturating_add(counts[i]);}
                rows.push((counts,*path));
            }
            Err(f)=> {
                status=1;
                let directory=matches!(f,OperandFailure::IsDirectory);
                let result=operand_failure("wc",path.unwrap_or("-"),f,cwd); stderr.extend(result.stderr);
                if directory {fallback=true; rows.push(([0;3],*path));}
            }
        }
    }
    let width=if fallback {if paths.len()==1 && selected==1 && rows.first().is_some_and(|r|r.1.is_none() || r.1==Some("-")){1}else{7}} else if paths.len()==1 && selected==1 {1} else {size.to_string().len()};
    if paths.len()>1 { rows.push((totals,Some("total"))); }
    let mut out=String::new();
    for (counts,path) in rows {
        let fields:Vec<_>=counts.iter().zip(flags).filter(|(_,f)|*f).map(|(v,_)|format!("{v:>width$}")).collect();
        out.push_str(&fields.join(" ")); if let Some(p)=path {out.push(' ');out.push_str(p);} out.push('\n');
    }
    let mut result=output(out.into_bytes(),status,cwd); result.stderr=stderr; Ok(result)
}
pub(super) fn sort(plan: &SortPlan, fs: &FileSystem, cwd: &Path, input: &[u8]) -> Result<BuiltinOutput, FlintError> {
    if let Some(construct) = &plan.refusal { return Err(unsupported(construct.clone())); }
    let operand=plan.paths.first().map(|p| p.as_str()).unwrap_or("-");
    let b=match read_input(fs,cwd,Some(operand),input)? {Ok(b)=>b,Err(f)=>return Ok(operand_failure("sort",operand,f,cwd))};
    let text=String::from_utf8_lossy(&b); let mut lines:Vec<_>=text.lines().collect();
    if plan.numeric {lines.sort_by(|a,b|a.trim().parse::<f64>().ok().partial_cmp(&b.trim().parse::<f64>().ok()).unwrap_or(std::cmp::Ordering::Equal));} else {lines.sort();}
    if plan.reverse { lines.reverse(); }
    if plan.unique { lines.dedup(); }
    Ok(output(lines.iter().flat_map(|l|l.as_bytes().iter().copied().chain(std::iter::once(b'\n'))).collect(),0,cwd))
}
pub(super) fn uniq(plan: &UniqPlan, fs: &FileSystem, cwd: &Path, input: &[u8]) -> Result<BuiltinOutput, FlintError> {
    if let Some(construct) = &plan.refusal { return Err(unsupported(construct.clone())); }
    let operand=plan.paths.first().map(|p| p.as_str()).unwrap_or("-");
    let b=match read_input(fs,cwd,Some(operand),input)? {
        Ok(b)=>b,Err(OperandFailure::IsDirectory)=>return Ok(output_with_stderr(format!("uniq: error reading '{}'\n",operand).into_bytes(),1,cwd)),
        Err(f)=>return Ok(operand_failure("uniq",operand,f,cwd)),
    };
    let text=String::from_utf8_lossy(&b); let lines:Vec<_>=text.lines().collect(); let mut out=String::new(); let mut i=0;
    while i<lines.len() {let mut j=i+1;while j<lines.len() && lines[j]==lines[i]{j+=1;} if plan.count{out.push_str(&format!("{:>7} ",j-i));} out.push_str(lines[i]);out.push('\n');i=j;}
    Ok(output(out.into_bytes(),0,cwd))
}

// ---------------------------------------------------------------------------
// C40 — diff (unified output only)
// ---------------------------------------------------------------------------

/// A refusal whose `construct` field stays `None`.
///
/// CD's observed contract splits its rejections two ways: structural refusals
/// (`cut with multiple files`) and `tee`/`wc` flag rejections carry a construct
/// through the shared rejector, while `diff`/`cut`/`tr` unknown-flag and
/// bad-class refusals carry `construct = None`. Both are `UnsupportedConstruct`;
/// only the construct field differs, and that difference is itself asserted.
pub(super) fn unsupported_plain(message: String) -> FlintError {
    FlintError::new(ErrorCode::UnsupportedConstruct, message)
}
fn runtime_error(message: &str) -> FlintError {
    FlintError::new(ErrorCode::ExecutionFailed, message.to_string())
}

/// CD's `diff` open failure. The absolute path and the host's own wording are
/// embedded, so parity tests pin the code and the IoFailure kind rather than
/// the literal text (FLINT-CD-003).
pub(super) fn open_failure(resolved: &Path, io_message: &str) -> FlintError {
    FlintError::new(
        ErrorCode::ExecutionFailed,
        format!("Flint could not open {}: {io_message}", resolved.display()),
    )
}
pub(super) fn diff_unknown_flag(flag: &str) -> FlintError {
    unsupported_plain(format!("diff supports unified output only (-u, --label); got {flag}"))
}
pub(super) fn diff_label_missing() -> FlintError {
    runtime_error("diff: --label requires a value")
}

/// CD's builtin line cap for `diff` inputs.
const DIFF_LINE_CAP: usize = 20_000;
/// Unified-diff context width.
///
/// Every observed CD case has at most three lines per side, so the reference
/// bank cannot distinguish a context width — 3 is the GNU default and is used
/// here. This is the one diff parameter the executed evidence does not pin.
const DIFF_CONTEXT: usize = 3;

pub(super) struct DiffSide { pub label: String, pub lines: Vec<String>, pub trailing_newline: bool }

pub(super) fn diff_side(label: String, bytes: &[u8]) -> Result<DiffSide, FlintError> {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<String> = text.lines().map(|line| line.to_string()).collect();
    if lines.len() > DIFF_LINE_CAP {
        return Err(runtime_error("diff inputs exceed the 20000-line builtin cap"));
    }
    Ok(DiffSide { label, lines, trailing_newline: text.ends_with('\n') })
}

enum Edit { Equal(usize, usize), Delete(usize), Insert(usize) }

/// Longest-common-subsequence edit script over line slices.
///
/// Common prefix and suffix are trimmed first, which keeps the dynamic-program
/// table small for the realistic case. Beyond `CELL_BUDGET` the remaining
/// middle is emitted as one delete-all/insert-all block: correct output, but
/// not minimal. That degradation is deliberate and bounded rather than an
/// unbounded table or a silently wrong script.
fn lcs_edits(a: &[String], b: &[String], offset: usize) -> Vec<Edit> {
    const CELL_BUDGET: usize = 4_000_000;
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 || n.saturating_mul(m) > CELL_BUDGET {
        let mut out = Vec::new();
        out.extend((0..n).map(|i| Edit::Delete(offset + i)));
        out.extend((0..m).map(|j| Edit::Insert(offset + j)));
        return out;
    }
    let mut table = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i][j] = if a[i] == b[j] {
                table[i + 1][j + 1] + 1
            } else {
                table[i][j + 1].max(table[i + 1][j])
            };
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            out.push(Edit::Equal(offset + i, offset + j));
            i += 1;
            j += 1;
        } else if table[i + 1][j] >= table[i][j + 1] {
            out.push(Edit::Delete(offset + i));
            i += 1;
        } else {
            out.push(Edit::Insert(offset + j));
            j += 1;
        }
    }
    out.extend((i..n).map(|k| Edit::Delete(offset + k)));
    out.extend((j..m).map(|k| Edit::Insert(offset + k)));
    out
}

fn line_edits(a: &[String], b: &[String]) -> Vec<Edit> {
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let mut edits: Vec<Edit> = (0..prefix).map(|i| Edit::Equal(i, i)).collect();
    edits.extend(lcs_edits(&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix], prefix));
    edits.extend((0..suffix).map(|k| {
        Edit::Equal(a.len() - suffix + k, b.len() - suffix + k)
    }));
    edits
}

/// Renders CD's unified diff. Returns an empty string when the sides are equal,
/// which is how `diff` reports "no differences" (status 0, no output).
pub(super) fn unified_diff(left: &DiffSide, right: &DiffSide) -> String {
    let edits = line_edits(&left.lines, &right.lines);
    if edits.iter().all(|edit| matches!(edit, Edit::Equal(..))) {
        return String::new();
    }
    // Group change runs, merging runs separated by no more than 2*CONTEXT
    // equal lines so their expanded context windows stay disjoint.
    let total = edits.len();
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < total {
        if matches!(edits[i], Edit::Equal(..)) {
            i += 1;
            continue;
        }
        let mut end = i;
        loop {
            while end < total && !matches!(edits[end], Edit::Equal(..)) {
                end += 1;
            }
            let mut look = end;
            while look < total && matches!(edits[look], Edit::Equal(..)) {
                look += 1;
            }
            if look < total && look - end <= 2 * DIFF_CONTEXT {
                end = look;
                continue;
            }
            break;
        }
        groups.push((i, end));
        i = end;
    }
    let mut out = String::new();
    // The file header is emitted once; each hunk follows with a bare `@@` line.
    out.push_str(&format!("--- {}\n+++ {}\n", left.label, right.label));
    for (start, end) in groups {
        let from = start.saturating_sub(DIFF_CONTEXT);
        let to = (end + DIFF_CONTEXT).min(total);
        let mut left_before = 0usize;
        let mut right_before = 0usize;
        let mut left_count = 0usize;
        let mut right_count = 0usize;
        for edit in &edits[..from] {
            match edit {
                // An equal line advances BOTH sides' line numbers. Counting it
                // for the left side only corrupts every hunk after the first.
                Edit::Equal(..) => {
                    left_before += 1;
                    right_before += 1;
                }
                Edit::Delete(_) => left_before += 1,
                Edit::Insert(_) => right_before += 1,
            }
        }
        for edit in &edits[from..to] {
            match edit {
                Edit::Equal(..) => {
                    left_count += 1;
                    right_count += 1;
                }
                Edit::Delete(_) => left_count += 1,
                Edit::Insert(_) => right_count += 1,
            }
        }
        let header = |before: usize, count: usize| {
            if count == 0 {
                format!("{before},0")
            } else if count == 1 {
                format!("{}", before + 1)
            } else {
                format!("{},{}", before + 1, count)
            }
        };
        out.push_str(&format!(
            "@@ -{} +{} @@\n",
            header(left_before, left_count),
            header(right_before, right_count)
        ));
        for edit in &edits[from..to] {
            match edit {
                Edit::Equal(l, r) => {
                    out.push(' ');
                    out.push_str(&left.lines[*l]);
                    out.push('\n');
                    if *l + 1 == left.lines.len() && !left.trailing_newline {
                        out.push_str("\\ No newline at end of file\n");
                    }
                    let _ = r;
                }
                Edit::Delete(l) => {
                    out.push('-');
                    out.push_str(&left.lines[*l]);
                    out.push('\n');
                    if *l + 1 == left.lines.len() && !left.trailing_newline {
                        out.push_str("\\ No newline at end of file\n");
                    }
                }
                Edit::Insert(r) => {
                    out.push('+');
                    out.push_str(&right.lines[*r]);
                    out.push('\n');
                    if *r + 1 == right.lines.len() && !right.trailing_newline {
                        out.push_str("\\ No newline at end of file\n");
                    }
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// C41 — cut
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FieldRange { pub start: usize, pub end: Option<usize> }

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CutPlan {
    pub delimiter: Option<String>,
    pub fields: Option<Vec<FieldRange>>,
    pub chars: Option<Vec<FieldRange>>,
    pub suppress: bool,
    pub paths: Vec<String>,
}

fn parse_field_list(spec: &str) -> Result<Vec<FieldRange>, FlintError> {
    let mut ranges = Vec::new();
    for part in spec.split(',') {
        if part.is_empty() {
            return Err(runtime_error("cut: invalid field value"));
        }
        let (head, tail) = match part.split_once('-') {
            Some((head, tail)) => (head, Some(tail)),
            None => (part, None),
        };
        let start: usize = head
            .parse()
            .map_err(|_| runtime_error("cut: invalid field value"))?;
        if start == 0 {
            return Err(runtime_error("cut: invalid field value: 0"));
        }
        // `None` means open-ended (`N-`). A bare `N` selects exactly field N,
        // so it carries an explicit end; conflating the two made `-f1,3`
        // return every field.
        let end = match tail {
            None => Some(start),
            Some("") => None,
            Some(rest) => Some(
                rest.parse::<usize>()
                    .map_err(|_| runtime_error("cut: invalid field value"))?,
            ),
        };
        ranges.push(FieldRange { start, end });
    }
    Ok(ranges)
}

pub(super) fn parse_cut(args: &[String]) -> Result<CutPlan, FlintError> {
    let mut delimiter = None;
    let mut fields = None;
    let mut chars = None;
    let mut suppress = false;
    let mut paths = Vec::new();
    let mut operands_only = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if operands_only {
            paths.push(arg.to_string());
            i += 1;
            continue;
        }
        // Attached values (`-d:`, `-f1,2`) and detached values (`-d :`) are
        // both accepted, matching the observed CD grammar.
        let (flag, attached) = if arg.starts_with("--") {
            (arg, None)
        } else if arg.starts_with('-') && arg.len() > 2 {
            (&arg[..2], Some(&arg[2..]))
        } else {
            (arg, None)
        };
        match flag {
            "--" => operands_only = true,
            "-s" => suppress = true,
            "-d" => {
                let value = match attached {
                    Some(value) => value.to_string(),
                    None => {
                        i += 1;
                        args.get(i)
                            .cloned()
                            .ok_or_else(|| runtime_error("cut: -d requires a value"))?
                    }
                };
                delimiter = Some(value);
            }
            "-f" => {
                let value = match attached {
                    Some(value) => value.to_string(),
                    None => {
                        i += 1;
                        args.get(i)
                            .cloned()
                            .ok_or_else(|| runtime_error("cut: -f requires a value"))?
                    }
                };
                fields = Some(parse_field_list(&value)?);
            }
            "-c" => {
                let value = match attached {
                    Some(value) => value.to_string(),
                    None => {
                        i += 1;
                        args.get(i)
                            .cloned()
                            .ok_or_else(|| runtime_error("cut: -c requires a value"))?
                    }
                };
                chars = Some(parse_field_list(&value)?);
            }
            other if other.starts_with('-') && other != "-" => {
                return Err(unsupported_plain(format!(
                    "cut supports -d -f -c -s; got {other}"
                )));
            }
            _ => paths.push(arg.to_string()),
        }
        i += 1;
    }
    if paths.len() > 1 {
        return Err(unsupported("cut with multiple files".to_string()));
    }
    Ok(CutPlan { delimiter, fields, chars, suppress, paths })
}

/// Rejoin the selected positions with `separator`.
///
/// CD rejoins fields with the delimiter it split on, so `-d: -f1,3` on
/// `a:b:c` yields `a:c`, while character mode concatenates with nothing.
fn select_ranges(parts: &[&str], ranges: &[FieldRange], separator: &str) -> String {
    let mut picked: Vec<&str> = Vec::new();
    for range in ranges {
        let last = range.end.unwrap_or(parts.len()).min(parts.len());
        for index in range.start..=last.max(range.start) {
            if index == 0 || index > parts.len() {
                continue;
            }
            picked.push(parts[index - 1]);
        }
    }
    picked.join(separator)
}

pub(super) fn cut(plan: &CutPlan, fs: &FileSystem, cwd: &Path, input: &[u8]) -> Result<BuiltinOutput, FlintError> {
    let operand = plan.paths.first().map(|path| path.as_str()).unwrap_or("-");
    // An unreadable operand is operational, matching `diff`: Flint's own open
    // error carrying the absolute path and the host's wording.
    let bytes = if real_path(operand) {
        match read_path(fs, operand, cwd) {
            Ok(bytes) => bytes,
            Err(error) => {
                let resolved = fs
                    .resolve_existing(cwd, Path::new(operand), crate::filesystem::EffectKind::Read)
                    .unwrap_or_else(|_| Path::new(operand).to_path_buf());
                return Err(open_failure(&resolved, &error.message));
            }
        }
    } else {
        input.to_vec()
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut out = String::new();
    let mut stderr = Vec::new();
    let mut status = 0;
    // The selector check lives inside the line loop, so empty input never
    // reaches it: `printf '' | cut` succeeds silently while `printf 'a\n' | cut`
    // refuses. That asymmetry is CD's observed behavior, reproduced exactly.
    for line in text.lines() {
        if plan.chars.is_none() && plan.fields.is_none() {
            stderr.extend_from_slice(
                b"cut: you must specify a list of fields (-f) or characters (-c)\n",
            );
            status = 1;
            break;
        }
        // `-c` is checked before `-f`, so characters win when both are given.
        if let Some(ranges) = &plan.chars {
            // `-c` positions are CHARACTERS, not bytes, so UTF-8 input is
            // indexed by char. Each char is owned first because `chars()`
            // yields `char` while the selector works over `&str`.
            let owned: Vec<String> = line.chars().map(|character| character.to_string()).collect();
            let characters: Vec<&str> = owned.iter().map(String::as_str).collect();
            out.push_str(&select_ranges(&characters, ranges, ""));
            out.push('\n');
            continue;
        }
        let ranges = plan.fields.as_ref().expect("fields present when chars are not");
        let delimiter = plan.delimiter.clone().unwrap_or_else(|| "\t".to_string());
        match line.find(&delimiter) {
            Some(_) => {
                let parts: Vec<&str> = line.split(&delimiter).collect();
                out.push_str(&select_ranges(&parts, ranges, &delimiter));
                out.push('\n');
            }
            // `-s` drops lines with no delimiter; without it the line passes
            // through unchanged.
            None => {
                if !plan.suppress {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
    }
    let mut result = output(out.into_bytes(), status, cwd);
    result.stderr = stderr;
    Ok(result)
}

// ---------------------------------------------------------------------------
// C41 — tr
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrPlan { pub delete: bool, pub sets: Vec<String> }

/// Character classes CD's `tr` accepts. Only the four the executed reference
/// proves are supported; anything else is refused with the observed message
/// rather than guessed at.
fn character_class(name: &str) -> Option<Vec<char>> {
    let class: Vec<char> = match name {
        "digit" => ('0'..='9').collect(),
        "lower" => ('a'..='z').collect(),
        "upper" => ('A'..='Z').collect(),
        // `[:space:]` includes the newline, which is why translating it to `-`
        // consumes the input's trailing newline.
        "space" => vec![' ', '\t', '\n', '\r', '\u{000b}', '\u{000c}'],
        _ => return None,
    };
    Some(class)
}

fn expand_set(spec: &str) -> Result<Vec<char>, FlintError> {
    let mut out = Vec::new();
    let characters: Vec<char> = spec.chars().collect();
    let mut i = 0;
    while i < characters.len() {
        let current = characters[i];
        if current == '\\' && i + 1 < characters.len() {
            let escaped = characters[i + 1];
            out.push(match escaped {
                't' => '\t',
                'n' => '\n',
                'r' => '\r',
                '\\' => '\\',
                other => other,
            });
            i += 2;
            continue;
        }
        if spec[..].starts_with("[:") {
            if let Some(close) = spec[i..].find(":]") {
                let name = &spec[i + 2..i + close];
                let class = character_class(name).ok_or_else(|| {
                    unsupported_plain(format!("tr does not support the [:{name}:] class"))
                })?;
                out.extend(class);
                i += close + 2;
                continue;
            }
        }
        // A range is `x-y` between two single characters.
        if i + 2 < characters.len() && characters[i + 1] == '-' {
            let start = current;
            let end = characters[i + 2];
            if (start as u32) <= (end as u32) {
                out.extend((start as u32..=end as u32).filter_map(char::from_u32));
                i += 3;
                continue;
            }
        }
        out.push(current);
        i += 1;
    }
    Ok(out)
}

pub(super) fn parse_tr(args: &[String]) -> Result<TrPlan, FlintError> {
    let mut delete = false;
    let mut sets = Vec::new();
    let mut operands_only = false;
    for arg in args {
        if operands_only {
            sets.push(arg.clone());
            continue;
        }
        match arg.as_str() {
            "--" => operands_only = true,
            "-d" => delete = true,
            other if other.starts_with('-') && other != "-" => {
                return Err(unsupported_plain(format!(
                    "tr supports SET1 SET2 and -d SET1; got {other}"
                )));
            }
            _ => sets.push(arg.clone()),
        }
    }
    Ok(TrPlan { delete, sets })
}

pub(super) fn tr(plan: &TrPlan, _fs: &FileSystem, cwd: &Path, input: &[u8]) -> Result<BuiltinOutput, FlintError> {
    // `tr` operands are character sets, never paths, so it declares no reads.
    if plan.sets.is_empty() {
        return Ok(output_with_stderr(b"tr: missing operand\n".to_vec(), 1, cwd));
    }
    let set1 = expand_set(&plan.sets[0])?;
    if plan.delete {
        let mut out = Vec::new();
        for byte in input {
            let character = *byte as char;
            if !set1.contains(&character) {
                out.push(*byte);
            }
        }
        return Ok(output(out, 0, cwd));
    }
    if plan.sets.len() < 2 {
        return Ok(output_with_stderr(b"tr: missing operand\n".to_vec(), 1, cwd));
    }
    let mut set2 = expand_set(&plan.sets[1])?;
    if set2.is_empty() {
        return Ok(output_with_stderr(
            b"tr: when not truncating set1, string2 must be non-empty\n".to_vec(),
            1,
            cwd,
        ));
    }
    // A shorter SET2 is padded with its final character; a longer SET2 simply
    // leaves its tail unused.
    if set2.len() < set1.len() {
        let last = *set2.last().expect("set2 is non-empty");
        set2.resize(set1.len(), last);
    }
    let mut out = Vec::new();
    for byte in input {
        let character = *byte as char;
        match set1.iter().position(|candidate| *candidate == character) {
            Some(index) => out.extend(set2[index].to_string().as_bytes()),
            None => out.push(*byte),
        }
    }
    Ok(output(out, 0, cwd))
}

// ---------------------------------------------------------------------------
// C41 — tee
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TeePlan { pub append: bool, pub paths: Vec<String> }

pub(super) fn parse_tee(args: &[String]) -> Result<TeePlan, FlintError> {
    let mut append = false;
    let mut paths = Vec::new();
    let mut operands_only = false;
    for arg in args {
        if operands_only {
            paths.push(arg.clone());
            continue;
        }
        match arg.as_str() {
            "--" => operands_only = true,
            "-a" | "--append" => append = true,
            // tee's flag rejection carries a construct through the shared
            // rejector, unlike cut/tr/diff whose flag refusals carry none.
            other if other.starts_with('-') && other != "-" => {
                return Err(bad_flag("tee", other, "-a --append"));
            }
            _ => paths.push(arg.clone()),
        }
    }
    Ok(TeePlan { append, paths })
}

pub(super) fn tee(plan: &TeePlan, fs: &FileSystem, cwd: &Path, input: &[u8]) -> Result<BuiltinOutput, FlintError> {
    let mut mutations = Vec::new();
    for path in &plan.paths {
        let written = fs.write(cwd, Path::new(path), input, plan.append)?;
        mutations.push(written);
    }
    let mut result = output(input.to_vec(), 0, cwd);
    result.mutations = mutations;
    Ok(result)
}
