use std::{
    collections::{BTreeMap, HashMap},
    io::{BufReader, Cursor, Read},
    sync::LazyLock,
    time::Duration,
};

use excelerate::{
    model::{CellValue, Spreadsheet, Worksheet},
    reader::xls::read_xls_from,
    writer::{write_xls_to, write_xlsx_to},
};
use quick_xml::{Reader as XmlReader, escape::resolve_xml_entity, events::Event};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

static IMPORT_LIMIT: LazyLock<std::sync::Arc<Semaphore>> =
    LazyLock::new(|| std::sync::Arc::new(Semaphore::new(4)));

pub async fn acquire_import_permit() -> Result<OwnedSemaphorePermit, &'static str> {
    tokio::time::timeout(
        Duration::from_secs(10),
        IMPORT_LIMIT.clone().acquire_owned(),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or("Too many spreadsheet imports are already running. Try again shortly.")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Csv,
    Xls,
    Xlsx,
}

impl Format {
    pub fn parse(extension: &str) -> Option<Self> {
        match extension.to_ascii_lowercase().as_str() {
            "csv" => Some(Self::Csv),
            "xls" => Some(Self::Xls),
            "xlsx" => Some(Self::Xlsx),
            _ => None,
        }
    }

    pub fn suffix(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Xls => "xls",
            Self::Xlsx => "xlsx",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Csv => "text/csv; charset=utf-8",
            Self::Xls => "application/vnd.ms-excel",
            Self::Xlsx => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        }
    }
}

pub type Rows = Vec<(usize, Vec<String>)>;
const MAX_ROWS: usize = 100_000;
const MAX_COLUMNS: usize = 256;
const LIMIT: &str = "The spreadsheet exceeds the row or column limit.";
const UNREADABLE: &str =
    "Could not read the spreadsheet. Open it in a spreadsheet editor and save it again.";
pub(crate) const MAX_CELLS: usize = 2_000_000;
const MAX_DECODED_TEXT: usize = 32 * 1024 * 1024;

pub(crate) fn read_roster(format: Format, input: &[u8]) -> Result<Rows, String> {
    let damaged = || {
        format!(
            "Could not read .{} file. It may be damaged, empty, password-protected, or saved with the wrong extension. Open it in a spreadsheet editor and save it again.",
            format.suffix()
        )
    };
    let rows = if format == Format::Csv {
        let text = std::str::from_utf8(input)
            .map_err(|_| "Could not decode CSV. Save the file as UTF-8 CSV.")?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        if text.contains('\0') {
            return Err("CSV contains binary data; save it as UTF-8 CSV.".into());
        }
        let numbers = csv_record_numbers(text).map_err(|error| match error {
            UNREADABLE => damaged(),
            _ => error.into(),
        })?;
        let mut csv = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .from_reader(text.as_bytes());
        let mut rows = Rows::new();
        let mut numbers = numbers.into_iter();
        for record in csv.records() {
            let record = record.map_err(|_| damaged())?;
            let number = numbers.next().ok_or_else(damaged)?;
            if record.iter().any(|value| !value.trim().is_empty()) {
                rows.push((
                    number,
                    record.iter().map(|value| value.trim().into()).collect(),
                ));
            }
        }
        if numbers.next().is_some() {
            return Err(damaged());
        }
        rows
    } else {
        read(format, input).map_err(|error| match error {
            UNREADABLE | "The spreadsheet has no sheets." => damaged(),
            "The spreadsheet is empty." => {
                "The spreadsheet is empty. Add a header and at least one data row.".into()
            }
            _ => error.into(),
        })?
    };
    if rows.is_empty() {
        return Err("The spreadsheet is empty. Add a header and at least one data row.".into());
    }
    Ok(rows)
}

fn csv_record_numbers(text: &str) -> Result<Vec<usize>, &'static str> {
    // Validate the quoting and count Python-style logical records before the CSV reader allocates cells.
    // The reader skips blank records, but Django counts them when naming an error's row.
    #[derive(Clone, Copy, PartialEq)]
    enum Field {
        Start,
        Plain,
        Quoted,
        Closed,
    }
    let mut state = Field::Start;
    let mut numbers = Vec::new();
    let mut number = 1;
    let mut columns = 1;
    let mut cells = 0;
    let mut has_data = false;
    let mut bytes = text.bytes().peekable();
    let mut record = |number, columns| {
        cells += columns;
        if numbers.len() == MAX_ROWS || cells > MAX_CELLS {
            return Err(LIMIT);
        }
        numbers.push(number);
        Ok(())
    };
    while let Some(byte) = bytes.next() {
        if state != Field::Quoted && matches!(byte, b'\r' | b'\n') {
            if byte == b'\r' && bytes.peek() == Some(&b'\n') {
                bytes.next();
            }
            if has_data {
                record(number, columns)?;
            }
            state = Field::Start;
            number += 1;
            columns = 1;
            has_data = false;
            continue;
        }
        has_data = true;
        state = match (state, byte) {
            (Field::Start | Field::Closed, b'"') => Field::Quoted,
            (Field::Quoted, b'"') => Field::Closed,
            (Field::Quoted, _) => Field::Quoted,
            (_, b',') => {
                columns += 1;
                if columns > MAX_COLUMNS {
                    return Err(LIMIT);
                }
                Field::Start
            }
            (Field::Closed, _) => return Err(UNREADABLE),
            _ => Field::Plain,
        };
    }
    if state == Field::Quoted {
        return Err(UNREADABLE);
    }
    if has_data {
        record(number, columns)?;
    }
    Ok(numbers)
}

pub fn read(format: Format, input: &[u8]) -> Result<Rows, &'static str> {
    let rows: Rows = match format {
        Format::Csv => {
            let text = std::str::from_utf8(input)
                .map_err(|_| "Could not decode the CSV. Save it as UTF-8.")?;
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            if text.contains('\0') {
                return Err("The CSV contains binary data.");
            }
            let mut csv = csv::ReaderBuilder::new()
                .has_headers(false)
                .flexible(true)
                .from_reader(text.as_bytes());
            csv.records()
                .enumerate()
                .map(|(index, record)| {
                    let values = record
                        .map_err(|_| UNREADABLE)?
                        .iter()
                        .map(str::trim)
                        .map(str::to_owned)
                        .collect();
                    Ok::<_, &'static str>((index + 1, values))
                })
                .collect::<Result<_, _>>()?
        }
        Format::Xlsx => read_xlsx_streaming(input)?,
        Format::Xls => {
            let file = read_xls_from(input).map_err(|_| UNREADABLE)?;
            let sheet = file.sheet(0).ok_or("The spreadsheet has no sheets.")?;
            let mut cells = BTreeMap::<usize, Vec<String>>::new();
            let mut cell_count = 0;
            let mut text_bytes = 0;
            for (address, cell) in sheet.iter() {
                text_bytes += source_text_bytes(&cell.value);
                if text_bytes > MAX_DECODED_TEXT {
                    return Err("The spreadsheet contains too much cell text.");
                }
                let value = text(&cell.value);
                if value.trim().is_empty() {
                    continue;
                }
                let row = address.row.one_based() as usize;
                let column = address.col.index() as usize;
                if column >= MAX_COLUMNS || row > MAX_ROWS {
                    return Err(LIMIT);
                }
                let entry = cells.entry(row).or_default();
                if entry.len() <= column {
                    cell_count += column + 1 - entry.len();
                    if cell_count > MAX_CELLS {
                        return Err(LIMIT);
                    }
                    entry.resize(column + 1, String::new());
                }
                entry[column] = if value.trim().len() == value.len() {
                    value
                } else {
                    value.trim().into()
                };
            }
            cells.into_iter().collect()
        }
    };
    let rows: Rows = rows
        .into_iter()
        .filter(|(_, values)| values.iter().any(|value| !value.is_empty()))
        .collect();
    if rows.is_empty() {
        return Err("The spreadsheet is empty.");
    }
    if rows.len() > MAX_ROWS || rows.iter().any(|(_, cells)| cells.len() > MAX_COLUMNS) {
        return Err(LIMIT);
    }
    Ok(rows)
}

/// Reads the first worksheet of an `.xlsx` workbook via a single streaming ZIP + XML pass.
///
/// Enforces an absolute decompressed archive cap, resolves workbook relationships directly,
/// unescapes XML character/entity references consistently, flattens shared strings without
/// retaining rich-text run trees, ignores formula expressions (reading cached values only),
/// and enforces row/column/cell/text-byte budgets during streaming so malformed or adversarial
/// workbooks cannot trigger multiplicative allocations.
fn read_xlsx_streaming(input: &[u8]) -> Result<Rows, &'static str> {
    const MAX_ENTRIES: usize = 512;
    const MAX_SHARED_STRINGS: usize = 500_000;
    const TOO_MUCH_TEXT: &str = "The spreadsheet contains too much cell text.";

    let mut archive = zip::ZipArchive::new(Cursor::new(input)).map_err(|_| UNREADABLE)?;
    if archive.len() > MAX_ENTRIES {
        return Err(UNREADABLE);
    }

    let mut entries_by_path: HashMap<String, usize> = HashMap::with_capacity(archive.len());
    let mut total_declared: u64 = 0;
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(|_| UNREADABLE)?;
        total_declared = total_declared.saturating_add(entry.size());
        if total_declared > MAX_DECODED_TEXT as u64 {
            return Err(TOO_MUCH_TEXT);
        }
        let normalized = normalize_zip_path(&entry.name().map_err(|_| UNREADABLE)?);
        entries_by_path.entry(normalized).or_insert(index);
    }

    // Stream-verify actual uncompressed bytes across every archive entry so lying ZIP
    // headers cannot bypass the 32 MiB absolute expansion budget.
    let mut total_expanded: u64 = 0;
    let mut scratch = [0_u8; 8192];
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|_| UNREADABLE)?;
        let remaining = (MAX_DECODED_TEXT as u64).saturating_sub(total_expanded);
        let mut bounded = entry.take(remaining.saturating_add(1));
        loop {
            let read = bounded.read(&mut scratch).map_err(|_| UNREADABLE)?;
            if read == 0 {
                break;
            }
            total_expanded = total_expanded.saturating_add(read as u64);
            if total_expanded > MAX_DECODED_TEXT as u64 {
                return Err(TOO_MUCH_TEXT);
            }
        }
    }

    // 1. Resolve workbook path from _rels/.rels (defaulting to xl/workbook.xml).
    let workbook_path = entries_by_path
        .get("_rels/.rels")
        .copied()
        .and_then(|idx| {
            let rels = parse_relationships(&mut archive, idx).ok()?;
            rels.into_values()
                .find(|(rel_type, _)| rel_type.ends_with("/officedocument"))
                .map(|(_, target)| resolve_ooxml_target("", &target))
        })
        .unwrap_or_else(|| "xl/workbook.xml".to_string());
    let workbook_index = *entries_by_path.get(&workbook_path).ok_or(UNREADABLE)?;

    // 2. Parse workbook.xml to find the first sheet's r:id.
    let first_sheet_rid = parse_first_sheet_rid(&mut archive, workbook_index)?
        .ok_or("The spreadsheet has no sheets.")?;

    // 3. Parse workbook relationships to locate the exact first sheet & sharedStrings paths.
    let (wb_dir, wb_rels_path) = workbook_rels_paths(&workbook_path);
    let wb_rels = entries_by_path
        .get(&wb_rels_path)
        .copied()
        .map(|idx| parse_relationships(&mut archive, idx))
        .transpose()?
        .unwrap_or_default();

    let first_sheet_path = wb_rels
        .get(&first_sheet_rid)
        .map(|(_, target)| resolve_ooxml_target(&wb_dir, target))
        .ok_or(UNREADABLE)?;
    let first_sheet_index = *entries_by_path.get(&first_sheet_path).ok_or(UNREADABLE)?;

    let shared_strings_path = wb_rels
        .values()
        .find(|(rel_type, _)| rel_type.ends_with("/sharedstrings"))
        .map(|(_, target)| resolve_ooxml_target(&wb_dir, target))
        .unwrap_or_else(|| resolve_ooxml_target(&wb_dir, "sharedStrings.xml"));

    // 4. Parse sharedStrings.xml (if present), flattening rich-text runs into plain Strings.
    let shared_strings = if let Some(&idx) = entries_by_path.get(&shared_strings_path) {
        parse_shared_strings(&mut archive, idx, MAX_SHARED_STRINGS, TOO_MUCH_TEXT)?
    } else {
        Vec::new()
    };

    // 5. Stream the first worksheet, enforcing cell and materialized-text limits live.
    parse_worksheet(
        &mut archive,
        first_sheet_index,
        &shared_strings,
        TOO_MUCH_TEXT,
    )
}

fn normalize_zip_path(raw: &str) -> String {
    let cleaned = raw.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for segment in cleaned.trim_start_matches('/').split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/").to_ascii_lowercase()
}

fn workbook_rels_paths(workbook_path: &str) -> (String, String) {
    match workbook_path.rsplit_once('/') {
        Some((dir, file)) => (dir.to_string(), format!("{dir}/_rels/{file}.rels")),
        None => (String::new(), format!("_rels/{workbook_path}.rels")),
    }
}

fn resolve_ooxml_target(base_dir: &str, target: &str) -> String {
    let normalized = target.replace('\\', "/");
    if normalized.starts_with('/') || base_dir.is_empty() {
        normalize_zip_path(&normalized)
    } else {
        normalize_zip_path(&format!("{base_dir}/{normalized}"))
    }
}

fn append_xml_ref(
    out: &mut String,
    event: &quick_xml::events::BytesRef<'_>,
) -> Result<(), &'static str> {
    if let Some(ch) = event.resolve_char_ref().map_err(|_| UNREADABLE)? {
        out.push(ch);
    } else if let Some(resolved) = resolve_xml_entity(event.as_ref()) {
        out.push_str(resolved);
    }
    Ok(())
}

fn parse_relationships(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    index: usize,
) -> Result<HashMap<String, (String, String)>, &'static str> {
    let entry = archive.by_index(index).map_err(|_| UNREADABLE)?;
    let mut reader = XmlReader::from_reader(BufReader::new(entry));
    let mut buf = Vec::new();
    let mut rels = HashMap::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(event) | Event::Empty(event))
                if xml_local_name(event.name().as_ref()) == "Relationship" =>
            {
                let mut id = None;
                let mut rel_type = String::new();
                let mut target = None;
                let mut external = false;
                for attribute in event.attributes() {
                    let attribute = attribute.map_err(|_| UNREADABLE)?;
                    let value = attribute
                        .normalized_value(quick_xml::XmlVersion::default())
                        .map_err(|_| UNREADABLE)?;
                    match xml_local_name(attribute.key.as_ref()) {
                        "Id" => id = Some(value.into_owned()),
                        "Type" => rel_type = value.to_ascii_lowercase(),
                        "Target" => target = Some(value.into_owned()),
                        "TargetMode" if value.eq_ignore_ascii_case("External") => external = true,
                        _ => {}
                    }
                }
                if !external && let (Some(id), Some(target)) = (id, target) {
                    rels.insert(id, (rel_type, target));
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => return Err(UNREADABLE),
            _ => {}
        }
        buf.clear();
    }
    Ok(rels)
}

fn parse_first_sheet_rid(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    index: usize,
) -> Result<Option<String>, &'static str> {
    let entry = archive.by_index(index).map_err(|_| UNREADABLE)?;
    let mut reader = XmlReader::from_reader(BufReader::new(entry));
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(event) | Event::Empty(event))
                if xml_local_name(event.name().as_ref()) == "sheet" =>
            {
                for attribute in event.attributes() {
                    let attribute = attribute.map_err(|_| UNREADABLE)?;
                    if xml_local_name(attribute.key.as_ref()) == "id" {
                        let value = attribute
                            .normalized_value(quick_xml::XmlVersion::default())
                            .map_err(|_| UNREADABLE)?;
                        return Ok(Some(value.into_owned()));
                    }
                }
                return Err(UNREADABLE);
            }
            Ok(Event::Eof) => return Ok(None),
            Err(_) => return Err(UNREADABLE),
            _ => {}
        }
        buf.clear();
    }
}

fn parse_shared_strings(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    index: usize,
    max_strings: usize,
    too_much_text: &'static str,
) -> Result<Vec<String>, &'static str> {
    let entry = archive.by_index(index).map_err(|_| UNREADABLE)?;
    let mut reader = XmlReader::from_reader(BufReader::new(entry));
    let mut buf = Vec::new();
    let mut strings = Vec::new();
    let mut total_bytes: usize = 0;
    let mut in_si = false;
    let mut in_text = false;
    let mut phonetic_depth: usize = 0;
    let mut current = String::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(event)) => match xml_local_name(event.name().as_ref()) {
                "si" => {
                    in_si = true;
                    in_text = false;
                    phonetic_depth = 0;
                    current.clear();
                }
                "rPh" if in_si => phonetic_depth += 1,
                "t" if in_si && phonetic_depth == 0 => in_text = true,
                _ => {}
            },
            Ok(Event::Empty(event)) if xml_local_name(event.name().as_ref()) == "si" => {
                if strings.len() >= max_strings {
                    return Err(too_much_text);
                }
                strings.push(String::new());
            }
            Ok(Event::Text(text)) if in_text => {
                let fragment = text.as_ref();
                total_bytes = total_bytes.saturating_add(fragment.len());
                if total_bytes > MAX_DECODED_TEXT {
                    return Err(too_much_text);
                }
                current.push_str(fragment);
            }
            Ok(Event::CData(text)) if in_text => {
                let fragment = text.as_ref();
                total_bytes = total_bytes.saturating_add(fragment.len());
                if total_bytes > MAX_DECODED_TEXT {
                    return Err(too_much_text);
                }
                current.push_str(fragment);
            }
            Ok(Event::GeneralRef(reference)) if in_text => {
                let before = current.len();
                append_xml_ref(&mut current, &reference)?;
                total_bytes = total_bytes.saturating_add(current.len().saturating_sub(before));
                if total_bytes > MAX_DECODED_TEXT {
                    return Err(too_much_text);
                }
            }
            Ok(Event::End(event)) => match xml_local_name(event.name().as_ref()) {
                "t" => in_text = false,
                "rPh" => phonetic_depth = phonetic_depth.saturating_sub(1),
                "si" if in_si => {
                    if strings.len() >= max_strings {
                        return Err(too_much_text);
                    }
                    strings.push(std::mem::take(&mut current));
                    in_si = false;
                    in_text = false;
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(_) => return Err(UNREADABLE),
            _ => {}
        }
        buf.clear();
    }
    Ok(strings)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CellKind {
    Number,
    SharedString,
    InlineString,
    FormulaString,
    Bool,
    Error,
}

fn parse_cell_ref(reference: &str) -> Option<(Option<usize>, usize)> {
    let mut col: usize = 0;
    let mut split = 0;
    for (idx, byte) in reference.bytes().enumerate() {
        if byte.is_ascii_alphabetic() {
            let digit = usize::from(byte.to_ascii_uppercase() - b'A') + 1;
            col = col.checked_mul(26)?.checked_add(digit)?;
            split = idx + 1;
        } else {
            break;
        }
    }
    if col == 0 {
        return None;
    }
    let row_part = &reference[split..];
    let row = if row_part.is_empty() {
        None
    } else {
        Some(row_part.parse::<usize>().ok()?)
    };
    Some((row, col - 1))
}

fn parse_worksheet(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    index: usize,
    shared_strings: &[String],
    too_much_text: &'static str,
) -> Result<Rows, &'static str> {
    let entry = archive.by_index(index).map_err(|_| UNREADABLE)?;
    let mut reader = XmlReader::from_reader(BufReader::new(entry));
    let mut buf = Vec::new();
    let mut cells = BTreeMap::<usize, Vec<String>>::new();
    let mut cell_count: usize = 0;
    let mut text_bytes: usize = 0;

    let mut current_row: usize = 0;
    let mut next_col: usize = 0;
    let mut in_cell = false;
    let mut cell_row: usize = 0;
    let mut cell_col: usize = 0;
    let mut cell_kind = CellKind::Number;
    let mut in_value = false;
    let mut in_inline = false;
    let mut in_inline_text = false;
    let mut phonetic_depth: usize = 0;
    let mut raw_value = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(event)) => match xml_local_name(event.name().as_ref()) {
                "row" => {
                    let mut explicit_row = None;
                    for attribute in event.attributes() {
                        let attribute = attribute.map_err(|_| UNREADABLE)?;
                        if xml_local_name(attribute.key.as_ref()) == "r" {
                            let val = attribute
                                .normalized_value(quick_xml::XmlVersion::default())
                                .map_err(|_| UNREADABLE)?;
                            explicit_row = val.trim().parse::<usize>().ok();
                        }
                    }
                    current_row = explicit_row.unwrap_or_else(|| current_row.saturating_add(1));
                    next_col = 0;
                }
                "c" => {
                    in_cell = true;
                    cell_kind = CellKind::Number;
                    in_value = false;
                    in_inline = false;
                    in_inline_text = false;
                    phonetic_depth = 0;
                    raw_value.clear();
                    let mut explicit_ref = None;
                    for attribute in event.attributes() {
                        let attribute = attribute.map_err(|_| UNREADABLE)?;
                        let val = attribute
                            .normalized_value(quick_xml::XmlVersion::default())
                            .map_err(|_| UNREADABLE)?;
                        match xml_local_name(attribute.key.as_ref()) {
                            "r" => explicit_ref = parse_cell_ref(val.trim()),
                            "t" => {
                                cell_kind = match val.as_ref() {
                                    "s" => CellKind::SharedString,
                                    "inlineStr" => CellKind::InlineString,
                                    "str" => CellKind::FormulaString,
                                    "b" => CellKind::Bool,
                                    "e" => CellKind::Error,
                                    _ => CellKind::Number,
                                };
                            }
                            _ => {}
                        }
                    }
                    match explicit_ref {
                        Some((Some(row), col)) => {
                            cell_row = row;
                            cell_col = col;
                        }
                        Some((None, col)) => {
                            cell_row = current_row.max(1);
                            cell_col = col;
                        }
                        None => {
                            cell_row = current_row.max(1);
                            cell_col = next_col;
                        }
                    }
                    next_col = cell_col.saturating_add(1);
                }
                "v" if in_cell && !in_inline => {
                    in_value = true;
                    raw_value.clear();
                }
                "is" if in_cell => {
                    in_inline = true;
                    phonetic_depth = 0;
                    raw_value.clear();
                }
                "rPh" if in_inline => phonetic_depth += 1,
                "t" if in_inline && phonetic_depth == 0 => in_inline_text = true,
                _ => {}
            },
            Ok(Event::Empty(event)) => match xml_local_name(event.name().as_ref()) {
                "row" => {
                    let mut explicit_row = None;
                    for attribute in event.attributes() {
                        let attribute = attribute.map_err(|_| UNREADABLE)?;
                        if xml_local_name(attribute.key.as_ref()) == "r" {
                            let val = attribute
                                .normalized_value(quick_xml::XmlVersion::default())
                                .map_err(|_| UNREADABLE)?;
                            explicit_row = val.trim().parse::<usize>().ok();
                        }
                    }
                    current_row = explicit_row.unwrap_or_else(|| current_row.saturating_add(1));
                    next_col = 0;
                }
                "c" => {
                    let mut explicit_col = None;
                    for attribute in event.attributes() {
                        let attribute = attribute.map_err(|_| UNREADABLE)?;
                        if xml_local_name(attribute.key.as_ref()) == "r" {
                            let val = attribute
                                .normalized_value(quick_xml::XmlVersion::default())
                                .map_err(|_| UNREADABLE)?;
                            explicit_col = parse_cell_ref(val.trim()).map(|(_, col)| col);
                        }
                    }
                    next_col = explicit_col.unwrap_or(next_col).saturating_add(1);
                }
                _ => {}
            },
            Ok(Event::Text(text)) if in_value || in_inline_text => {
                let fragment = text.as_ref();
                if raw_value.len().saturating_add(fragment.len()) > MAX_DECODED_TEXT {
                    return Err(too_much_text);
                }
                raw_value.push_str(fragment);
            }
            Ok(Event::CData(text)) if in_value || in_inline_text => {
                let fragment = text.as_ref();
                if raw_value.len().saturating_add(fragment.len()) > MAX_DECODED_TEXT {
                    return Err(too_much_text);
                }
                raw_value.push_str(fragment);
            }
            Ok(Event::GeneralRef(reference)) if in_value || in_inline_text => {
                append_xml_ref(&mut raw_value, &reference)?;
                if raw_value.len() > MAX_DECODED_TEXT {
                    return Err(too_much_text);
                }
            }
            Ok(Event::End(event)) => match xml_local_name(event.name().as_ref()) {
                "v" => in_value = false,
                "t" => in_inline_text = false,
                "rPh" => phonetic_depth = phonetic_depth.saturating_sub(1),
                "is" => in_inline = false,
                "c" if in_cell => {
                    in_cell = false;
                    in_value = false;
                    in_inline = false;
                    in_inline_text = false;
                    let resolved: Option<&str> = match cell_kind {
                        CellKind::SharedString => {
                            let trimmed = raw_value.trim();
                            if trimmed.is_empty() {
                                None
                            } else {
                                let shared_idx =
                                    trimmed.parse::<usize>().map_err(|_| UNREADABLE)?;
                                Some(shared_strings.get(shared_idx).ok_or(UNREADABLE)?.as_str())
                            }
                        }
                        CellKind::InlineString | CellKind::FormulaString => {
                            Some(raw_value.as_str())
                        }
                        CellKind::Bool => {
                            let trimmed = raw_value.trim();
                            if trimmed.is_empty() {
                                None
                            } else if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") {
                                Some("True")
                            } else {
                                Some("False")
                            }
                        }
                        CellKind::Error => None,
                        CellKind::Number => {
                            let trimmed = raw_value.trim();
                            if trimmed.is_empty() {
                                None
                            } else {
                                Some(trimmed)
                            }
                        }
                    };
                    if let Some(raw_text) = resolved {
                        let formatted_number;
                        let value = if cell_kind == CellKind::Number
                            && let Ok(number) = raw_text.parse::<f64>()
                            && number.is_finite()
                        {
                            formatted_number = number.to_string();
                            formatted_number.as_str()
                        } else {
                            raw_text
                        };
                        text_bytes = text_bytes.saturating_add(value.len());
                        if text_bytes > MAX_DECODED_TEXT {
                            return Err(too_much_text);
                        }
                        let trimmed = value.trim();
                        if !trimmed.is_empty() {
                            if cell_col >= MAX_COLUMNS || cell_row == 0 || cell_row > MAX_ROWS {
                                return Err(LIMIT);
                            }
                            let entry = cells.entry(cell_row).or_default();
                            if entry.len() <= cell_col {
                                cell_count = cell_count.saturating_add(cell_col + 1 - entry.len());
                                if cell_count > MAX_CELLS {
                                    return Err(LIMIT);
                                }
                                entry.resize(cell_col + 1, String::new());
                            }
                            entry[cell_col] = trimmed.to_owned();
                        }
                    }
                    raw_value.clear();
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(_) => return Err(UNREADABLE),
            _ => {}
        }
        buf.clear();
    }
    Ok(cells.into_iter().collect())
}

fn xml_local_name(raw: &str) -> &str {
    raw.rsplit(':').next().unwrap_or(raw)
}

fn source_text_bytes(value: &CellValue) -> usize {
    match value {
        CellValue::Text(value) => value.len(),
        CellValue::RichText(runs) => runs.iter().map(|run| run.text.len()).sum(),
        CellValue::Formula {
            cached: Some(result),
            ..
        } => source_text_bytes(result),
        _ => 0,
    }
}

fn text(value: &CellValue) -> String {
    match value {
        CellValue::Text(value) => value.to_string(),
        CellValue::Number(number) => number.to_string(),
        CellValue::Bool(value) => {
            if *value {
                "True".into()
            } else {
                "False".into()
            }
        }
        CellValue::RichText(runs) => runs.iter().map(|run| run.text.as_str()).collect(),
        CellValue::Formula {
            cached: Some(result),
            ..
        } => text(result),
        CellValue::Empty | CellValue::Error(_) | CellValue::Formula { .. } => String::new(),
    }
}

pub fn write(
    format: Format,
    headers: &[&str],
    rows: &[Vec<String>],
    byte_order_mark: bool,
) -> Result<Vec<u8>, &'static str> {
    write_sheet(format, headers, rows, byte_order_mark, "Data")
}

pub(crate) fn write_roster(
    format: Format,
    headers: &[&str],
    rows: &[Vec<String>],
) -> Result<Vec<u8>, &'static str> {
    let sheet = if format == Format::Xlsx {
        "Sheet"
    } else {
        "Data"
    };
    write_sheet(format, headers, rows, true, sheet)
}

fn write_sheet(
    format: Format,
    headers: &[&str],
    rows: &[Vec<String>],
    byte_order_mark: bool,
    sheet_name: &str,
) -> Result<Vec<u8>, &'static str> {
    const ERROR: &str = "Could not write the spreadsheet. Check the cell text and file size.";
    if format == Format::Csv {
        let mut data = if byte_order_mark {
            vec![0xef, 0xbb, 0xbf]
        } else {
            Vec::new()
        };
        {
            let mut writer = csv::WriterBuilder::new()
                .terminator(csv::Terminator::CRLF)
                .from_writer(&mut data);
            writer.write_record(headers).map_err(|_| ERROR)?;
            for row in rows {
                writer.write_record(row).map_err(|_| ERROR)?;
            }
            writer.flush().map_err(|_| ERROR)?;
        }
        return Ok(data);
    }
    let mut workbook = Spreadsheet::empty();
    let mut sheet = Worksheet::new(sheet_name).map_err(|_| ERROR)?;
    for (column, header) in headers.iter().enumerate() {
        sheet
            .set_at(1, column as u32 + 1, *header)
            .map_err(|_| ERROR)?;
    }
    for (index, row) in rows.iter().enumerate() {
        for (column, value) in row.iter().enumerate() {
            if value.encode_utf16().count() > 32_767 || value.contains('\0') {
                return Err(ERROR);
            }
            sheet
                .set_at(index as u32 + 2, column as u32 + 1, value.as_str())
                .map_err(|_| ERROR)?;
        }
    }
    workbook.add_sheet(sheet).map_err(|_| ERROR)?;
    let mut output = Vec::new();
    if format == Format::Xls {
        if rows.len() >= 65_536 || headers.len() > 256 {
            return Err(ERROR);
        }
        write_xls_to(&workbook, &mut output).map_err(|_| ERROR)?;
    } else {
        write_xlsx_to(&workbook, Cursor::new(&mut output)).map_err(|_| ERROR)?;
    }
    Ok(output)
}

pub fn normalized_header(value: &str) -> String {
    value
        .split('(')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_and_excel_preserve_unicode_and_literal_formula_text() {
        let rows = vec![
            vec!["École, “Example”".into(), "-1".into()],
            vec!["=1+2".into(), "17".into()],
        ];
        for format in [Format::Csv, Format::Xls, Format::Xlsx] {
            let file = write(format, &["school", "id"], &rows, true).unwrap();
            let read = read(format, &file).unwrap();
            assert_eq!(read[0], (1, vec!["school".into(), "id".into()]));
            assert_eq!(read[1].1, rows[0]);
            assert_eq!(read[2].1, rows[1]);
        }
    }

    #[test]
    fn xlsx_reader_rejects_damaged_files_and_files_that_are_not_zips() {
        let rows = vec![vec!["Example School".into(), "17".into()]];
        let file = write(Format::Xlsx, &["school", "id"], &rows, true).unwrap();
        assert!(read(Format::Xlsx, &file).is_ok());

        // A changed byte inside the first entry, which starts after its 30-byte header and name.
        let mut changed = file.clone();
        changed[30 + usize::from(file[26]) + 8] ^= 0xff;
        for damaged in [
            &changed,
            &file[..file.len() / 2],
            b"school,id\nExample School,17\n",
            b"",
        ] {
            assert_eq!(read(Format::Xlsx, damaged), Err(UNREADABLE));
        }
    }

    fn build_custom_xlsx(
        sheet_path: &str,
        shared_path: &str,
        shared_xml: &str,
        sheet_xml: &str,
    ) -> Vec<u8> {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let mut buffer = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buffer);
            let options = SimpleFileOptions::default();
            zip.start_file("[Content_Types].xml", options).unwrap();
            zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"></Types>"#).unwrap();

            zip.start_file("xl/workbook.xml", options).unwrap();
            zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#).unwrap();

            let sheet_target = sheet_path.strip_prefix("xl/").unwrap_or(sheet_path);
            let shared_target = shared_path.strip_prefix("xl/").unwrap_or(shared_path);
            let rels = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="{sheet_target}"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="{shared_target}"/></Relationships>"#
            );
            zip.start_file("xl/_rels/workbook.xml.rels", options)
                .unwrap();
            zip.write_all(rels.as_bytes()).unwrap();

            zip.start_file(shared_path, options).unwrap();
            zip.write_all(shared_xml.as_bytes()).unwrap();

            zip.start_file(sheet_path, options).unwrap();
            zip.write_all(sheet_xml.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        buffer.into_inner()
    }

    #[test]
    fn xlsx_streaming_reader_blocks_rich_text_char_ref_and_remapped_bombs() {
        let big_run = "A".repeat(64 * 1024);
        let shared_strings = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="600" uniqueCount="1"><si><r><t>{big_run}</t></r></si></sst>"#
        );
        let mut sheet = String::from(
            r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
        );
        for row in 1..=600 {
            // Exercises numeric char-ref encoding on both attribute t="&#115;" and <v>&#48;</v>
            sheet.push_str(&format!(
                r#"<row r="{row}"><c r="A{row}" t="&#115;"><v>&#48;</v></c></row>"#
            ));
        }
        sheet.push_str("</sheetData></worksheet>");

        // Remapped non-standard worksheet + sharedStrings paths via workbook.xml.rels
        let payload = build_custom_xlsx("xl/data.xml", "xl/strings.xml", &shared_strings, &sheet);
        assert!(payload.len() < 32 * 1024);
        assert_eq!(
            read(Format::Xlsx, &payload),
            Err("The spreadsheet contains too much cell text.")
        );

        // Empty rich-text runs + large shared formula are flattened/ignored without memory blowup
        let empty_runs = "<r><t/></r>".repeat(2_000);
        let safe_shared = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si>{empty_runs}<r><t>OK &amp; &#65;</t></r></si></sst>"#
        );
        let safe_sheet = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="&#115;"><v>&#48;</v></c><c r="B1" t="str"><f t="shared" si="0">="ignored"</f><v>cached</v></c></row></sheetData></worksheet>"#;
        let safe_payload =
            build_custom_xlsx("xl/data.xml", "xl/strings.xml", &safe_shared, safe_sheet);
        assert_eq!(
            read(Format::Xlsx, &safe_payload).unwrap(),
            vec![(1, vec!["OK & A".to_string(), "cached".to_string()])]
        );
    }
}
