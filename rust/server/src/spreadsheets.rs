use std::{
    collections::BTreeMap,
    io::{BufReader, Cursor, Read},
    sync::LazyLock,
    time::Duration,
};

use excelerate::{
    model::{CellValue, Spreadsheet, Worksheet},
    reader::{xls::read_xls_from, xlsx::read_xlsx_from_limited},
    writer::{write_xls_to, write_xlsx_to},
};
use quick_xml::{Reader as XmlReader, events::Event};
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
pub(super) const MAX_CELLS: usize = 2_000_000;
const MAX_DECODED_TEXT: usize = 32 * 1024 * 1024;

pub(super) fn read_roster(format: Format, input: &[u8]) -> Result<Rows, String> {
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
        Format::Xls | Format::Xlsx => {
            if format == Format::Xlsx {
                preflight_xlsx(input)?;
            }
            let file = match format {
                Format::Xls => read_xls_from(input),
                Format::Xlsx => read_xlsx_from_limited(Cursor::new(input), MAX_DECODED_TEXT as u64),
                Format::Csv => unreachable!(),
            }
            .map_err(|_| UNREADABLE)?;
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
    if rows.len() > 100_000 || rows.iter().any(|(_, cells)| cells.len() > 256) {
        return Err("The spreadsheet exceeds the row or column limit.");
    }
    Ok(rows)
}

fn preflight_xlsx(input: &[u8]) -> Result<(), &'static str> {
    const MAX_ENTRIES: usize = 512;
    const MAX_SHARED_STRINGS: usize = 500_000;
    const TOO_MUCH_TEXT: &str = "The spreadsheet contains too much cell text.";

    let mut archive = zip::ZipArchive::new(Cursor::new(input)).map_err(|_| UNREADABLE)?;
    if archive.len() > MAX_ENTRIES {
        return Err(UNREADABLE);
    }

    // Enforce an absolute decompressed budget across all entries (declared and actual bytes)
    // before excelerate parses the workbook, preventing zip-ratio bypasses.
    let mut total_declared: u64 = 0;
    let mut shared_strings_index = None;
    let mut worksheet_indices = Vec::new();
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(|_| UNREADABLE)?;
        total_declared = total_declared.saturating_add(entry.size());
        if total_declared > MAX_DECODED_TEXT as u64 {
            return Err(TOO_MUCH_TEXT);
        }
        let normalized = entry.name().replace('\\', "/").to_ascii_lowercase();
        if normalized == "xl/sharedstrings.xml" {
            shared_strings_index = Some(index);
        } else if normalized.starts_with("xl/worksheets/") && normalized.ends_with(".xml") {
            worksheet_indices.push(index);
        }
    }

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

    // Measure each shared string's byte length without cloning its text, then stream
    // every worksheet to bound materialized cell count and cloned rich-text bytes.
    let mut shared_lengths = Vec::new();
    if let Some(index) = shared_strings_index {
        let entry = archive.by_index(index).map_err(|_| UNREADABLE)?;
        let mut reader = XmlReader::from_reader(BufReader::new(entry));
        let mut buf = Vec::new();
        let mut in_si = false;
        let mut in_text = false;
        let mut current_len: usize = 0;
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(event)) => match xml_local_name(event.name().as_ref()) {
                    "si" => {
                        in_si = true;
                        current_len = 0;
                    }
                    "t" if in_si => in_text = true,
                    _ => {}
                },
                Ok(Event::Empty(event)) if xml_local_name(event.name().as_ref()) == "si" => {
                    if shared_lengths.len() >= MAX_SHARED_STRINGS {
                        return Err(TOO_MUCH_TEXT);
                    }
                    shared_lengths.push(0);
                }
                Ok(Event::Text(text)) if in_text => {
                    current_len = current_len.saturating_add(text.len());
                }
                Ok(Event::CData(text)) if in_text => {
                    current_len = current_len.saturating_add(text.len());
                }
                Ok(Event::End(event)) => match xml_local_name(event.name().as_ref()) {
                    "t" => in_text = false,
                    "si" if in_si => {
                        if shared_lengths.len() >= MAX_SHARED_STRINGS {
                            return Err(TOO_MUCH_TEXT);
                        }
                        shared_lengths.push(current_len);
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
    }

    let mut total_cells: usize = 0;
    let mut total_materialized: usize = 0;
    for index in worksheet_indices {
        let entry = archive.by_index(index).map_err(|_| UNREADABLE)?;
        let mut reader = XmlReader::from_reader(BufReader::new(entry));
        let mut buf = Vec::new();
        let mut cell_is_shared = false;
        let mut in_value = false;
        let mut in_inline_text = false;
        let mut shared_ref_text = String::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(event)) => match xml_local_name(event.name().as_ref()) {
                    "c" => {
                        total_cells = total_cells.saturating_add(1);
                        if total_cells > MAX_CELLS {
                            return Err(LIMIT);
                        }
                        cell_is_shared = cell_type_is_shared(&event);
                        shared_ref_text.clear();
                    }
                    "v" if cell_is_shared => {
                        in_value = true;
                        shared_ref_text.clear();
                    }
                    "t" => in_inline_text = true,
                    _ => {}
                },
                Ok(Event::Empty(event)) if xml_local_name(event.name().as_ref()) == "c" => {
                    total_cells = total_cells.saturating_add(1);
                    if total_cells > MAX_CELLS {
                        return Err(LIMIT);
                    }
                }
                Ok(Event::Text(text)) => {
                    if in_value && cell_is_shared {
                        shared_ref_text.push_str(text.as_ref());
                    } else if in_inline_text {
                        total_materialized = total_materialized.saturating_add(text.len());
                        if total_materialized > MAX_DECODED_TEXT {
                            return Err(TOO_MUCH_TEXT);
                        }
                    }
                }
                Ok(Event::CData(text)) if in_inline_text => {
                    total_materialized = total_materialized.saturating_add(text.len());
                    if total_materialized > MAX_DECODED_TEXT {
                        return Err(TOO_MUCH_TEXT);
                    }
                }
                Ok(Event::End(event)) => match xml_local_name(event.name().as_ref()) {
                    "v" => {
                        if in_value && cell_is_shared {
                            if let Ok(shared_idx) = shared_ref_text.trim().parse::<usize>()
                                && let Some(&byte_len) = shared_lengths.get(shared_idx)
                            {
                                total_materialized = total_materialized.saturating_add(byte_len);
                                if total_materialized > MAX_DECODED_TEXT {
                                    return Err(TOO_MUCH_TEXT);
                                }
                            }
                            in_value = false;
                        }
                    }
                    "t" => in_inline_text = false,
                    "c" => {
                        cell_is_shared = false;
                        in_value = false;
                    }
                    _ => {}
                },
                Ok(Event::Eof) => break,
                Err(_) => return Err(UNREADABLE),
                _ => {}
            }
            buf.clear();
        }
    }
    Ok(())
}

fn xml_local_name(raw: &str) -> &str {
    raw.rsplit(':').next().unwrap_or(raw)
}

fn cell_type_is_shared(event: &quick_xml::events::BytesStart<'_>) -> bool {
    event.attributes().flatten().any(|attribute| {
        xml_local_name(attribute.key.as_ref()) == "t" && attribute.value.as_ref() == "s"
    })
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

pub(super) fn write_roster(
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
    fn xlsx_preflight_rejects_repeated_rich_text_shared_string_bomb() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let mut buffer = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buffer);
            let options = SimpleFileOptions::default();
            zip.start_file("[Content_Types].xml", options).unwrap();
            zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"></Types>"#).unwrap();

            // One 64 KiB rich-text shared string referenced 600 times -> ~38.4 MiB materialized
            // while the entire compressed XLSX is only a few kilobytes.
            let big_run = "A".repeat(64 * 1024);
            let shared_strings = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="600" uniqueCount="1"><si><r><t>{big_run}</t></r></si></sst>"#
            );
            zip.start_file("xl/sharedStrings.xml", options).unwrap();
            zip.write_all(shared_strings.as_bytes()).unwrap();

            let mut sheet = String::from(
                r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
            );
            for row in 1..=600 {
                sheet.push_str(&format!(
                    r#"<row r="{row}"><c r="A{row}" t="s"><v>0</v></c></row>"#
                ));
            }
            sheet.push_str("</sheetData></worksheet>");
            zip.start_file("xl/worksheets/sheet1.xml", options).unwrap();
            zip.write_all(sheet.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        let payload = buffer.into_inner();
        assert!(payload.len() < 32 * 1024);
        assert_eq!(
            read(Format::Xlsx, &payload),
            Err("The spreadsheet contains too much cell text.")
        );
    }
}
