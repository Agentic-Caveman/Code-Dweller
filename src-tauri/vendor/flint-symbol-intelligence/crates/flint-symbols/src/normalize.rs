//! Deterministic normalization of LSP symbol responses.

use crate::document::{lsp_to_source_position, PositionEncoding};
use crate::name_path::NamePath;
use crate::{
    sha256_hex, LanguageKey, NormalizedSymbol, SourceRange, SymbolError, SymbolErrorCode,
    SymbolKind,
};
use lsp_types::{DocumentSymbol, DocumentSymbolResponse, SymbolInformation};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SymbolAddress {
    pub project_id: String,
    pub language: LanguageKey,
    pub server_component: String,
    pub server_version: String,
    pub generation: u64,
    pub epoch: u64,
    pub path: PathBuf,
    pub selection_range: SourceRange,
    pub kind: SymbolKind,
    pub name_path: String,
}

struct AddressEntry {
    address: SymbolAddress,
    bytes: usize,
    used: u64,
}

#[derive(Default)]
pub(crate) struct AddressRegistry {
    entries: HashMap<String, AddressEntry>,
    bytes: usize,
    tick: u64,
}

impl AddressRegistry {
    pub fn insert(&mut self, address: SymbolAddress) -> Result<String, SymbolError> {
        let encoded = serde_json::to_vec(&address)
            .map_err(|error| SymbolError::new(SymbolErrorCode::InternalError, error.to_string()))?;
        let handle = format!("sym_v1_{}", sha256_hex(&encoded));
        self.tick += 1;
        if let Some(existing) = self.entries.get_mut(&handle) {
            existing.used = self.tick;
            return Ok(handle);
        }
        let bytes = handle.len() + encoded.len();
        self.entries.insert(
            handle.clone(),
            AddressEntry {
                address,
                bytes,
                used: self.tick,
            },
        );
        self.bytes += bytes;
        while self.entries.len() > crate::limits::HANDLE_REGISTRY_MAX_ENTRIES
            || self.bytes > crate::limits::HANDLE_REGISTRY_MAX_BYTES
        {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(handle, entry)| (entry.used, *handle))
                .map(|(handle, _)| handle.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(removed.bytes);
            }
        }
        Ok(handle)
    }

    pub fn resolve(
        &mut self,
        handle: &str,
        project_id: &str,
        generation: u64,
        epoch: u64,
    ) -> Result<SymbolAddress, SymbolError> {
        let Some(entry) = self.entries.get_mut(handle) else {
            return Err(SymbolError::new(SymbolErrorCode::AddressStale, "symbol address is not active"));
        };
        if entry.address.project_id != project_id
            || entry.address.generation != generation
            || entry.address.epoch != epoch
        {
            return Err(SymbolError::new(SymbolErrorCode::AddressStale, "symbol address belongs to a stale session"));
        }
        self.tick += 1;
        entry.used = self.tick;
        Ok(entry.address.clone())
    }
}

pub(crate) struct NormalizeContext<'a> {
    pub project_id: &'a str,
    pub language: LanguageKey,
    pub server_component: &'a str,
    pub server_version: &'a str,
    pub generation: u64,
    pub epoch: u64,
    pub position_encoding: PositionEncoding,
}

pub(crate) fn parse_document_response(value: serde_json::Value) -> Result<DocumentSymbolResponse, SymbolError> {
    serde_json::from_value(value).map_err(|error| {
        SymbolError::new(
            SymbolErrorCode::ProtocolViolation,
            format!("invalid document-symbol response: {error}"),
        )
    })
}

pub(crate) fn normalize_nested(
    symbols: Vec<DocumentSymbol>,
    path: &Path,
    text: &str,
    context: &NormalizeContext<'_>,
    registry: &mut AddressRegistry,
) -> Result<Vec<NormalizedSymbol>, SymbolError> {
    normalize_siblings(symbols, &[], path, text, context, registry)
}

fn normalize_siblings(
    mut symbols: Vec<DocumentSymbol>,
    parents: &[String],
    path: &Path,
    text: &str,
    context: &NormalizeContext<'_>,
    registry: &mut AddressRegistry,
) -> Result<Vec<NormalizedSymbol>, SymbolError> {
    symbols.sort_by_key(document_sort_key);
    let mut totals = BTreeMap::<String, usize>::new();
    for symbol in &symbols {
        *totals.entry(symbol.name.clone()).or_default() += 1;
    }
    let mut offsets = BTreeMap::<String, usize>::new();
    let mut normalized = Vec::with_capacity(symbols.len());
    for symbol in symbols {
        let offset = offsets.entry(symbol.name.clone()).or_default();
        let segment = if totals[&symbol.name] > 1 {
            let segment = format!("{}[{}]", symbol.name, *offset);
            *offset += 1;
            segment
        } else {
            symbol.name.clone()
        };
        let mut segments = parents.to_vec();
        segments.push(segment);
        let name_path = NamePath::from_segments(false, &segments)?.as_str().to_string();
        let range = convert_range(text, symbol.range, context.position_encoding)?;
        let selection_range = convert_range(text, symbol.selection_range, context.position_encoding)?;
        let kind = normalize_kind(symbol.kind);
        let children = normalize_siblings(
            symbol.children.unwrap_or_default(),
            &segments,
            path,
            text,
            context,
            registry,
        )?;
        let address = SymbolAddress {
            project_id: context.project_id.into(),
            language: context.language,
            server_component: context.server_component.into(),
            server_version: context.server_version.into(),
            generation: context.generation,
            epoch: context.epoch,
            path: path.to_path_buf(),
            selection_range,
            kind,
            name_path: name_path.clone(),
        };
        normalized.push(NormalizedSymbol {
            symbol_id: registry.insert(address)?,
            name: symbol.name,
            name_path,
            kind,
            language: context.language,
            path: path.to_path_buf(),
            range,
            selection_range,
            container_name: parents.last().cloned(),
            children,
            body: None,
            external: false,
        });
    }
    normalized.sort_by(symbol_order);
    Ok(normalized)
}

pub(crate) fn normalize_flat(
    mut symbols: Vec<(SymbolInformation, PathBuf, String, bool)>,
    context: &NormalizeContext<'_>,
    registry: &mut AddressRegistry,
) -> Result<Vec<NormalizedSymbol>, SymbolError> {
    symbols.sort_by(|left, right| {
        left.1
            .cmp(&right.1)
            .then(left.0.location.range.start.line.cmp(&right.0.location.range.start.line))
            .then(left.0.location.range.start.character.cmp(&right.0.location.range.start.character))
            .then(left.0.name.cmp(&right.0.name))
    });
    let mut totals = BTreeMap::<(Option<String>, String), usize>::new();
    for (symbol, _, _, _) in &symbols {
        *totals
            .entry((symbol.container_name.clone(), symbol.name.clone()))
            .or_default() += 1;
    }
    let mut offsets = BTreeMap::<(Option<String>, String), usize>::new();
    let mut normalized = Vec::with_capacity(symbols.len());
    for (symbol, path, text, external) in symbols {
        let key = (symbol.container_name.clone(), symbol.name.clone());
        let offset = offsets.entry(key.clone()).or_default();
        let segment = if totals[&key] > 1 {
            let segment = format!("{}[{}]", symbol.name, *offset);
            *offset += 1;
            segment
        } else {
            symbol.name.clone()
        };
        let mut segments = symbol.container_name.iter().cloned().collect::<Vec<_>>();
        segments.push(segment);
        let name_path = NamePath::from_segments(false, &segments)?.as_str().to_string();
        let range = convert_range(&text, symbol.location.range, context.position_encoding)?;
        let kind = normalize_kind(symbol.kind);
        let address = SymbolAddress {
            project_id: context.project_id.into(),
            language: context.language,
            server_component: context.server_component.into(),
            server_version: context.server_version.into(),
            generation: context.generation,
            epoch: context.epoch,
            path: path.clone(),
            selection_range: range,
            kind,
            name_path: name_path.clone(),
        };
        normalized.push(NormalizedSymbol {
            symbol_id: registry.insert(address)?,
            name: symbol.name,
            name_path,
            kind,
            language: context.language,
            path,
            range,
            selection_range: range,
            container_name: symbol.container_name,
            children: Vec::new(),
            body: None,
            external,
        });
    }
    normalized.sort_by(symbol_order);
    Ok(normalized)
}

fn convert_range(
    text: &str,
    range: lsp_types::Range,
    encoding: PositionEncoding,
) -> Result<SourceRange, SymbolError> {
    Ok(SourceRange {
        start: lsp_to_source_position(text, range.start, encoding)?,
        end: lsp_to_source_position(text, range.end, encoding)?,
    })
}

fn document_sort_key(symbol: &DocumentSymbol) -> (u32, u32, String, i32) {
    (
        symbol.selection_range.start.line,
        symbol.selection_range.start.character,
        symbol.name.clone(),
        serde_json::to_value(symbol.kind)
            .ok()
            .and_then(|value| value.as_i64())
            .unwrap_or_default() as i32,
    )
}

pub(crate) fn symbol_order(left: &NormalizedSymbol, right: &NormalizedSymbol) -> std::cmp::Ordering {
    left.path
        .cmp(&right.path)
        .then(left.range.start.cmp(&right.range.start))
        .then(left.name_path.cmp(&right.name_path))
        .then(kind_number(left.kind).cmp(&kind_number(right.kind)))
        .then(left.symbol_id.cmp(&right.symbol_id))
}

pub(crate) fn remint_symbols(
    symbols: &mut [NormalizedSymbol],
    context: &NormalizeContext<'_>,
    registry: &mut AddressRegistry,
) -> Result<(), SymbolError> {
    for symbol in symbols {
        symbol.symbol_id = registry.insert(SymbolAddress {
            project_id: context.project_id.into(),
            language: context.language,
            server_component: context.server_component.into(),
            server_version: context.server_version.into(),
            generation: context.generation,
            epoch: context.epoch,
            path: symbol.path.clone(),
            selection_range: symbol.selection_range,
            kind: symbol.kind,
            name_path: symbol.name_path.clone(),
        })?;
        remint_symbols(&mut symbol.children, context, registry)?;
    }
    Ok(())
}

fn normalize_kind(kind: lsp_types::SymbolKind) -> SymbolKind {
    use lsp_types::SymbolKind as L;
    if kind == L::FILE { SymbolKind::File }
    else if kind == L::MODULE { SymbolKind::Module }
    else if kind == L::NAMESPACE { SymbolKind::Namespace }
    else if kind == L::PACKAGE { SymbolKind::Package }
    else if kind == L::CLASS { SymbolKind::Class }
    else if kind == L::METHOD { SymbolKind::Method }
    else if kind == L::PROPERTY { SymbolKind::Property }
    else if kind == L::FIELD { SymbolKind::Field }
    else if kind == L::CONSTRUCTOR { SymbolKind::Constructor }
    else if kind == L::ENUM { SymbolKind::Enum }
    else if kind == L::INTERFACE { SymbolKind::Interface }
    else if kind == L::FUNCTION { SymbolKind::Function }
    else if kind == L::VARIABLE { SymbolKind::Variable }
    else if kind == L::CONSTANT { SymbolKind::Constant }
    else if kind == L::STRING { SymbolKind::String }
    else if kind == L::NUMBER { SymbolKind::Number }
    else if kind == L::BOOLEAN { SymbolKind::Boolean }
    else if kind == L::ARRAY { SymbolKind::Array }
    else if kind == L::OBJECT { SymbolKind::Object }
    else if kind == L::KEY { SymbolKind::Key }
    else if kind == L::NULL { SymbolKind::Null }
    else if kind == L::ENUM_MEMBER { SymbolKind::EnumMember }
    else if kind == L::STRUCT { SymbolKind::Struct }
    else if kind == L::EVENT { SymbolKind::Event }
    else if kind == L::OPERATOR { SymbolKind::Operator }
    else if kind == L::TYPE_PARAMETER { SymbolKind::TypeParameter }
    else { SymbolKind::Unknown }
}

fn kind_number(kind: SymbolKind) -> u8 {
    kind as u8
}
