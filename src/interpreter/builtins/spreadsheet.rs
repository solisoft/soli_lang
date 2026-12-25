//! Spreadsheet parsing and export built-in functions (CSV and Excel).
//!
//! Provides the Spreadsheet class for parsing and exporting spreadsheet files:
//! - Spreadsheet.csv(content) - Parse CSV string to array
//! - Spreadsheet.csv_file(path) - Parse CSV file to array
//! - Spreadsheet.excel(path, sheet?) - Parse one sheet of an Excel file to array
//! - Spreadsheet.excel_sheets(path) - Parse every sheet: hash of name => array
//! - Spreadsheet.to_csv(data) - Convert array to CSV string
//! - Spreadsheet.csv_write(data, path) - Write array to CSV file
//! - Spreadsheet.excel_write(data, path) - Write array (one sheet) or hash of
//!   sheet name => array (one sheet each) to an Excel file

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::rc::Rc;

use calamine::{Data, DataRef, Reader, Xlsx, XlsxError};
use csv::ReaderBuilder;
use std::io::Write;

use crate::interpreter::environment::Environment;
use crate::interpreter::value::{Class, HashKey, HashPairs, NativeFunction, SoliStr, Value};

fn parse_csv_content(content: &str) -> Result<Value, String> {
    read_csv(content.as_bytes(), "Spreadsheet.csv")
}

fn validate_headers(headers: &[String], op: &str) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for header in headers {
        if !seen.insert(header) {
            return Err(format!("{op}() duplicate column {header:?}"));
        }
    }
    Ok(())
}

fn read_csv(input: impl std::io::Read, op: &str) -> Result<Value, String> {
    let mut reader = ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_reader(input);

    let headers: Vec<String> = reader
        .headers()
        .map_err(|e| format!("{op}() error reading headers: {}", e))?
        .iter()
        .map(|s| s.to_string())
        .collect();

    validate_headers(&headers, op)?;
    let mut rows: Vec<Value> = Vec::new();

    for (index, result) in reader.records().enumerate() {
        let record = result.map_err(|e| format!("{op}() error reading row: {}", e))?;
        if record.len() > headers.len() {
            return Err(format!(
                "{op}() row {} has {} cells for {} columns",
                index + 2,
                record.len(),
                headers.len()
            ));
        }
        let hash_pairs = headers
            .iter()
            .zip(record.iter())
            .map(|(k, v)| {
                let key = crate::interpreter::value::HashKey::String(k.clone().into());
                let value = if v.is_empty() {
                    Value::Null
                } else {
                    Value::String(v.to_string().into())
                };
                (key, value)
            })
            .collect::<HashPairs>();
        rows.push(Value::Hash(Rc::new(RefCell::new(hash_pairs))));
    }

    Ok(Value::Array(Rc::new(RefCell::new(rows))))
}

fn parse_csv_file(path: &str) -> Result<Value, String> {
    // Through the SEC-006 jail like every other path-taking builtin. `File.*`,
    // `slurp` and `Image.*` were confined; the spreadsheet readers and writers
    // opened whatever string they were handed, which is the same
    // user-influenced-path problem the jail exists for.
    let path =
        &crate::interpreter::builtins::file::resolve_readable_path(path, "Spreadsheet.csv_file")?;
    let file = File::open(path).map_err(|e| {
        format!(
            "Spreadsheet.csv_file() cannot open {}: {}",
            path.display(),
            e
        )
    })?;
    read_csv(file, "Spreadsheet.csv_file")
}

fn parse_excel_file(path: &str, sheet: Option<&str>) -> Result<Value, String> {
    let mut workbook = open_xlsx(path, "Spreadsheet.excel")?;
    let sheet_name = match sheet {
        Some(name) => {
            if !workbook.sheet_names().iter().any(|n| n == name) {
                return Err(format!(
                    "Spreadsheet.excel() {} has no sheet named \"{}\" (sheets: {})",
                    path,
                    name,
                    workbook.sheet_names().join(", ")
                ));
            }
            name.to_string()
        }
        None => workbook
            .sheet_names()
            .first()
            .cloned()
            .ok_or_else(|| "Spreadsheet.excel() file has no sheets".to_string())?,
    };
    let mut cells_left = max_workbook_cells();
    read_sheet(
        &mut workbook,
        &sheet_name,
        "Spreadsheet.excel",
        &mut cells_left,
    )
}

/// Every sheet of the workbook, in workbook order: name => rows.
fn parse_excel_sheets(path: &str) -> Result<Value, String> {
    let mut workbook = open_xlsx(path, "Spreadsheet.excel_sheets")?;
    let mut sheets = HashPairs::default();
    let mut cells_left = max_workbook_cells();
    for name in workbook.sheet_names() {
        let rows = read_sheet(
            &mut workbook,
            &name,
            "Spreadsheet.excel_sheets",
            &mut cells_left,
        )?;
        sheets.insert(
            crate::interpreter::value::HashKey::String(name.into()),
            rows,
        );
    }
    Ok(Value::Hash(Rc::new(RefCell::new(sheets))))
}

/// Open a workbook through the SEC-006 jail and `O_NOFOLLOW`, like `File.*`
/// and `Spreadsheet.csv_file`. `calamine::open_workbook` took the string as
/// given, so under `soli serve` a request that chose the path could read any
/// workbook the process could reach, or follow a planted symlink out of the
/// app root.
///
/// A workbook is untrusted input as soon as an app imports what its users
/// upload, so it is bounded before calamine sees it: the file itself
/// ([`max_workbook_bytes`]) and the sum of the sizes its zip directory
/// declares once inflated ([`max_inflated_workbook_bytes`]) — the parts
/// calamine reads into memory. A panic inside the parser becomes an error
/// (see [`guard_parser`]).
fn open_xlsx(path: &str, op: &str) -> Result<Xlsx<BufReader<File>>, String> {
    let resolved = crate::interpreter::builtins::file::resolve_readable_path(path, op)?;
    let mut file = crate::interpreter::builtins::file::open_for_read(&resolved, false)
        .map_err(|e| format!("{}() cannot open {}: {}", op, path, e))?;
    check_workbook_size(&mut file, op, path)?;
    guard_parser(op, || {
        Xlsx::new(BufReader::new(file)).map_err(|e| format!("{}() cannot open {}: {}", op, path, e))
    })
}

/// Default cap on a workbook file read by `Spreadsheet.excel*`: 50 MiB.
const DEFAULT_MAX_WORKBOOK_BYTES: u64 = 50 * 1024 * 1024;
/// Default cap on the cells one call builds: ten million.
const DEFAULT_MAX_WORKBOOK_CELLS: u64 = 10_000_000;
/// Default cap on the inflated size of a workbook's parts: 512 MiB.
const DEFAULT_MAX_INFLATED_WORKBOOK_BYTES: u64 = 512 * 1024 * 1024;

fn env_bytes(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|&bytes| bytes > 0)
        .unwrap_or(default)
}

/// `SOLI_SPREADSHEET_MAX_BYTES`, default 50 MiB.
fn max_workbook_bytes() -> u64 {
    env_bytes("SOLI_SPREADSHEET_MAX_BYTES", DEFAULT_MAX_WORKBOOK_BYTES)
}

/// `SOLI_SPREADSHEET_MAX_INFLATED_BYTES`, default 512 MiB.
fn max_inflated_workbook_bytes() -> u64 {
    env_bytes(
        "SOLI_SPREADSHEET_MAX_INFLATED_BYTES",
        DEFAULT_MAX_INFLATED_WORKBOOK_BYTES,
    )
}

/// `SOLI_SPREADSHEET_MAX_CELLS`, default ten million: rows times columns, blank
/// cells included, over every sheet the call reads.
fn max_workbook_cells() -> u64 {
    env_bytes("SOLI_SPREADSHEET_MAX_CELLS", DEFAULT_MAX_WORKBOOK_CELLS)
}

/// Refuse a workbook larger than the caps before it is parsed, then rewind.
/// The inflated total comes from the zip's central directory, which a hostile
/// file can understate; it stops the honest zip bomb, and the parser's own
/// bounds (calamine ≥ 0.38, RUSTSEC-2026-0436) stop the rest.
fn check_workbook_size(file: &mut File, op: &str, path: &str) -> Result<(), String> {
    use std::io::{Seek, SeekFrom};
    let len = file
        .metadata()
        .map_err(|e| format!("{}() cannot read {}: {}", op, path, e))?
        .len();
    let max = max_workbook_bytes();
    if len > max {
        return Err(format!(
            "{}() {} is {} bytes, over the {} byte limit (SOLI_SPREADSHEET_MAX_BYTES)",
            op, path, len, max
        ));
    }
    let inflated = inflated_size(file, op, path)?;
    let max_inflated = max_inflated_workbook_bytes();
    if inflated > max_inflated {
        return Err(format!(
            "{}() {} inflates to {} bytes, over the {} byte limit (SOLI_SPREADSHEET_MAX_INFLATED_BYTES)",
            op, path, inflated, max_inflated
        ));
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("{}() cannot read {}: {}", op, path, e))?;
    Ok(())
}

/// The size of every part of the workbook once inflated, from the zip's central
/// directory.
///
/// Added up here: `ZipArchive::decompressed_size` answers `None` as soon as one
/// part has its size written after it (a data descriptor), which is how
/// LibreOffice and Google Sheets write every part. The directory has the size
/// either way.
fn inflated_size(file: &mut File, op: &str, path: &str) -> Result<u64, String> {
    guard_parser(op, || {
        let archive = zip::ZipArchive::new(file)
            .map_err(|e| format!("{}() {} is not an xlsx workbook: {}", op, path, e))?;
        (0..archive.len()).try_fold(0u64, |total, part| {
            let part = archive
                .by_index_data(part)
                .map_err(|e| format!("{}() cannot read {}: {}", op, path, e))?;
            Ok(total.saturating_add(part.size()))
        })
    })
}

/// Run a parsing step, turning a panic inside the zip or spreadsheet parser
/// into an error: a malformed upload must fail its own call, not the request
/// (or the job) around it.
fn guard_parser<T>(op: &str, parse: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(parse)).unwrap_or_else(|_| {
        Err(format!(
            "{}() could not parse the workbook: the file is malformed",
            op
        ))
    })
}

/// A cell with something in it, `(row, column)` first.
type FilledCell<'a> = ((u32, u32), DataRef<'a>);

/// The filled cells of a sheet, in reading order; `None` when there are more
/// than `limit`. A sheet that is no worksheet (a chart) has none.
fn filled_cells<'a>(
    workbook: &'a mut Xlsx<BufReader<File>>,
    sheet_name: &str,
    limit: u64,
) -> Result<Option<Vec<FilledCell<'a>>>, XlsxError> {
    let mut reader = match workbook.worksheet_cells_reader(sheet_name) {
        Ok(reader) => reader,
        Err(XlsxError::NotAWorksheet(_)) => return Ok(Some(Vec::new())),
        Err(e) => return Err(e),
    };
    let mut cells = Vec::new();
    while let Some(cell) = reader.next_cell()? {
        if matches!(cell.get_value(), DataRef::Empty) {
            continue;
        }
        if cells.len() as u64 == limit {
            return Ok(None);
        }
        cells.push((cell.get_position(), cell.get_value().clone()));
    }
    // Files are free to list cells in any order. Stable: of two cells at one
    // place, the one listed last wins.
    cells.sort_by_key(|(position, _)| *position);
    Ok(Some(cells))
}

/// One sheet as an array of hashes keyed by its first row, taking its cells
/// from `cells_left`.
///
/// Read cell by cell. calamine's own `worksheet_range` allocates the rectangle
/// between the first and the last filled cell before anything can look at it,
/// and two cells are enough to make that the 17 billion of a full sheet.
fn read_sheet(
    workbook: &mut Xlsx<BufReader<File>>,
    sheet_name: &str,
    caller: &str,
    cells_left: &mut u64,
) -> Result<Value, String> {
    let too_large = || {
        format!(
            "{caller}() sheet \"{sheet_name}\" takes the workbook over the {} cell limit, \
             blank cells included (SOLI_SPREADSHEET_MAX_CELLS)",
            max_workbook_cells()
        )
    };
    let limit = *cells_left;
    let cells = guard_parser(caller, || {
        filled_cells(workbook, sheet_name, limit)
            .map_err(|e| format!("{}() error reading sheet: {}", caller, e))
    })?
    .ok_or_else(too_large)?;

    let (Some(((first_row, _), _)), Some(((last_row, _), _))) = (cells.first(), cells.last())
    else {
        return Ok(Value::Array(Rc::new(RefCell::new(Vec::new()))));
    };
    let (first_row, last_row) = (*first_row, *last_row);
    let columns = cells.iter().map(|((_, column), _)| *column);
    let (first_column, last_column) = columns.fold((u32::MAX, 0), |(low, high), column| {
        (low.min(column), high.max(column))
    });
    let width = u64::from(last_column - first_column) + 1;
    let height = u64::from(last_row - first_row) + 1;
    *cells_left = width
        .checked_mul(height)
        .and_then(|size| cells_left.checked_sub(size))
        .ok_or_else(too_large)?;

    let mut texts = SharedTexts::default();
    let mut cells = cells.into_iter().peekable();
    // The next row, as wide as the sheet.
    let mut read_row = |row: u32| -> Vec<DataRef<'_>> {
        let mut line = vec![DataRef::Empty; width as usize];
        while let Some(((_, column), cell)) = cells.next_if(|((at, _), _)| *at == row) {
            line[(column - first_column) as usize] = cell;
        }
        line
    };

    let headers: Vec<String> = read_row(first_row)
        .into_iter()
        .map(|cell| Data::from(cell).to_string())
        .collect();
    validate_headers(&headers, caller)?;
    let keys: Vec<HashKey> = headers
        .into_iter()
        .map(|header| HashKey::String(header.into()))
        .collect();

    let mut rows: Vec<Value> = Vec::with_capacity((last_row - first_row) as usize);
    for row in first_row..last_row {
        let pairs = keys
            .iter()
            .cloned()
            .zip(read_row(row + 1).into_iter().map(|cell| texts.value(cell)))
            .collect::<HashPairs>();
        rows.push(Value::Hash(Rc::new(RefCell::new(pairs))));
    }
    Ok(Value::Array(Rc::new(RefCell::new(rows))))
}

/// The texts of a workbook's shared table already made into Soli strings, by
/// the place of the text. A long one is stored once in the file however many
/// cells show it; a copy for each cell made gigabytes of a small upload.
#[derive(Default)]
struct SharedTexts(HashMap<*const u8, SoliStr>);

impl SharedTexts {
    fn value(&mut self, cell: DataRef<'_>) -> Value {
        match cell {
            DataRef::Empty => Value::Null,
            DataRef::SharedString("") => Value::String(SoliStr::new()),
            DataRef::SharedString(text) => Value::String(
                self.0
                    .entry(text.as_ptr())
                    .or_insert_with(|| text.into())
                    .clone(),
            ),
            DataRef::String(s) | DataRef::DateTimeIso(s) | DataRef::DurationIso(s) => {
                Value::String(s.into())
            }
            DataRef::Float(f) => Value::Float(f),
            DataRef::Int(i) => Value::Int(i),
            DataRef::Bool(b) => Value::Bool(b),
            DataRef::DateTime(dt) => Value::String(dt.to_string().into()),
            DataRef::Error(e) => Value::String(format!("<error: {:?}>", e).into()),
        }
    }
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::String(s) => s.clone().to_string(),
        Value::Decimal(d) => d.to_string(),
        Value::Array(arr) => {
            let items: Vec<String> = arr.borrow().iter().map(value_to_string).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Hash(hash) => {
            let pairs: Vec<String> = hash
                .borrow()
                .iter()
                .map(|(k, v)| format!("{}: {}", k, value_to_string(v)))
                .collect();
            format!("{{{}}}", pairs.join(", "))
        }
        _ => value.to_string(),
    }
}

/// Resolve keys once for both formats. Keep typed cells until the writer
/// chooses a representation, including for symbol keys.
fn extract_rows_for(
    data: &Rc<RefCell<Vec<Value>>>,
    columns: Option<Vec<String>>,
) -> Result<(Vec<String>, Vec<Vec<Value>>), String> {
    let mut headers = columns;
    let mut rows = Vec::new();
    for (idx, row) in data.borrow().iter().enumerate() {
        let Value::Hash(hash) = row else {
            return Err(format!("Data must be an array of hashes (row {})", idx + 1));
        };
        let hash = hash.borrow();
        let mut cells = HashMap::with_capacity(hash.len());
        for (key, value) in hash.iter() {
            let name = key.json_key();
            if cells.insert(name, value).is_some() {
                return Err(format!(
                    "Duplicate column {:?} in row {}",
                    key.json_key(),
                    idx + 1
                ));
            }
        }
        let columns = headers.get_or_insert_with(|| {
            let mut keys: Vec<_> = cells.keys().map(|k| k.to_string()).collect();
            keys.sort();
            keys
        });
        rows.push(
            columns
                .iter()
                .map(|k| {
                    cells
                        .get(k.as_str())
                        .copied()
                        .cloned()
                        .unwrap_or(Value::Null)
                })
                .collect(),
        );
    }
    Ok((headers.unwrap_or_default(), rows))
}

fn to_csv_string(data: &Rc<RefCell<Vec<Value>>>) -> Result<String, String> {
    let (headers, rows) = extract_rows_for(data, None)?;

    let line = |cells: &[String]| {
        // CSV readers skip blank lines. An explicitly quoted field is a record.
        if cells.len() == 1 && cells[0].is_empty() {
            return "\"\"".to_string();
        }
        cells
            .iter()
            .map(|cell| csv_field(cell))
            .collect::<Vec<_>>()
            .join(",")
    };
    let mut csv_content = String::new();
    csv_content.push_str(&line(&headers));
    csv_content.push('\n');

    for row in rows {
        csv_content.push_str(&line(&row.iter().map(value_to_string).collect::<Vec<_>>()));
        csv_content.push('\n');
    }

    Ok(csv_content)
}

/// One cell of a CSV line.
///
/// Cells used to be joined as they were. A name holding a comma shifted its
/// row's columns, one holding a line break forged a row (`x\nroot,admin` in
/// an export an administrator opens), and a quote broke the file for other
/// parsers. A cell with any of those is quoted, its quotes doubled.
///
/// A cell that starts as a formula (`=`, `+`, `-`, `@`, a tab or a carriage
/// return) is what a spreadsheet runs when the file is opened: it gets a
/// leading apostrophe, which makes it text. Plain numbers are left alone.
fn csv_field(cell: &str) -> String {
    let formula =
        cell.starts_with(['=', '+', '-', '@', '\t', '\r']) && cell.parse::<f64>().is_err();
    let cell = if formula {
        std::borrow::Cow::Owned(format!("'{cell}"))
    } else {
        std::borrow::Cow::Borrowed(cell)
    };
    if cell.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", cell.replace('"', "\"\""))
    } else {
        cell.into_owned()
    }
}

fn write_csv_file(data: &Rc<RefCell<Vec<Value>>>, path: &str) -> Result<Value, String> {
    let csv_content = to_csv_string(data)?;
    // The jail and `O_NOFOLLOW`, as `File.write`: `File::create` followed a
    // symlink planted at the target and truncated whatever it pointed to.
    crate::interpreter::builtins::file::write_bytes_jailed(
        path,
        "Spreadsheet.csv_write",
        csv_content.as_bytes(),
    )?;
    Ok(Value::Null)
}

/// Spreadsheet column name for a 0-based index: 0 -> A, 25 -> Z, 26 -> AA.
fn column_letters(index: usize) -> String {
    let mut n = index + 1;
    let mut out = Vec::new();
    while n > 0 {
        let rem = (n - 1) % 26;
        out.push((b'A' + rem as u8) as char);
        n = (n - 1) / 26;
    }
    out.iter().rev().collect()
}

/// One sheet to write: its name, rows and optional column list.
struct SheetSpec {
    name: String,
    data: Rc<RefCell<Vec<Value>>>,
    columns: Option<Vec<String>>,
}

fn write_excel_file(
    data: &Rc<RefCell<Vec<Value>>>,
    path: &str,
    columns: Option<Vec<String>>,
) -> Result<Value, String> {
    write_excel_workbook(
        vec![SheetSpec {
            name: "Sheet1".to_string(),
            data: data.clone(),
            columns,
        }],
        path,
    )
}

fn write_excel_workbook(sheets: Vec<SheetSpec>, path: &str) -> Result<Value, String> {
    if sheets.is_empty() {
        return Err("Spreadsheet.excel_write() needs at least one sheet".to_string());
    }
    let mut seen: Vec<String> = Vec::new();
    let mut workbook = XlsxWorkbook::default();
    for spec in sheets {
        check_sheet_name(&spec.name)?;
        let folded = spec.name.to_lowercase();
        if seen.contains(&folded) {
            return Err(format!(
                "Spreadsheet.excel_write() sheet name \"{}\" is used twice (Excel ignores case)",
                spec.name
            ));
        }
        seen.push(folded);
        workbook
            .sheets
            .push((spec.name, sheet_rows(&spec.data, spec.columns)?));
    }

    let bytes = workbook
        .to_bytes()
        .map_err(|e| format!("Spreadsheet.excel_write() cannot build {}: {}", path, e))?;
    // Built in memory, then written through the jail and `O_NOFOLLOW` like
    // `File.write`. `File::create(path)` took the string as given: a request
    // choosing the path could truncate any file the process could write.
    crate::interpreter::builtins::file::write_bytes_jailed(
        path,
        "Spreadsheet.excel_write",
        &bytes,
    )?;

    Ok(Value::Null)
}

/// Excel refuses to open a workbook whose sheet name is empty, longer than
/// 31 characters, holds one of `: \ / ? * [ ]`, starts or ends with an
/// apostrophe, or is the reserved `History`.
fn check_sheet_name(name: &str) -> Result<(), String> {
    let problem = if name.is_empty() {
        Some("is empty".to_string())
    } else if name.chars().count() > 31 {
        Some("is longer than 31 characters".to_string())
    } else if let Some(c) = name
        .chars()
        .find(|c| matches!(c, ':' | '\\' | '/' | '?' | '*' | '[' | ']'))
    {
        Some(format!("contains '{}'", c))
    } else if name.starts_with('\'') || name.ends_with('\'') {
        Some("starts or ends with an apostrophe".to_string())
    } else if name.eq_ignore_ascii_case("history") {
        Some("is reserved by Excel".to_string())
    } else {
        None
    };
    match problem {
        Some(why) => Err(format!(
            "Spreadsheet.excel_write() sheet name \"{}\" {}",
            name, why
        )),
        None => Ok(()),
    }
}

/// The `<sheetData>` rows of one sheet: a header row, then one row per hash.
fn sheet_rows(
    data: &Rc<RefCell<Vec<Value>>>,
    columns: Option<Vec<String>>,
) -> Result<String, String> {
    let (headers, rows) = extract_rows_for(data, columns)?;

    validate_headers(&headers, "Spreadsheet.excel_write")?;
    let mut sheet = XlsxSheet::new();
    sheet.row(headers.iter().map(|header| Cell::Text(header)));
    for row in rows {
        // Excel retains 15 significant decimal digits. Larger integer IDs
        // must stay text, even when f64 happens to represent one exactly.
        let texts: Vec<_> = row.iter().map(value_to_string).collect();
        sheet.row(row.iter().zip(&texts).map(|(value, text)| match value {
            Value::Int(n) if n.unsigned_abs() < 1_000_000_000_000_000 => Cell::Number(*n as f64),
            Value::Float(f) => Cell::Number(*f),
            _ => Cell::Text(text),
        }));
    }
    Ok(sheet.rows)
}

/// One cell of a written sheet.
enum Cell<'a> {
    Number(f64),
    Text(&'a str),
}

/// The rows of one sheet, as `<row>` XML.
struct XlsxSheet {
    rows: String,
    row_count: usize,
}

impl XlsxSheet {
    fn new() -> Self {
        XlsxSheet {
            rows: String::new(),
            row_count: 0,
        }
    }

    fn row<'a>(&mut self, cells: impl IntoIterator<Item = Cell<'a>>) {
        use std::fmt::Write as _;
        self.row_count += 1;
        let row = self.row_count;
        let _ = write!(self.rows, "<row r=\"{row}\">");
        for (col_idx, cell) in cells.into_iter().enumerate() {
            let reference = format!("{}{row}", column_letters(col_idx));
            match cell {
                Cell::Number(n) if n.is_finite() => {
                    let _ = write!(self.rows, "<c r=\"{reference}\"><v>{n}</v></c>");
                }
                // NaN and infinities have no spreadsheet number; keep the text.
                Cell::Number(n) => {
                    let _ = write!(
                        self.rows,
                        "<c r=\"{reference}\" t=\"inlineStr\"><is><t>{n}</t></is></c>"
                    );
                }
                Cell::Text(text) => {
                    let _ = write!(
                        self.rows,
                        "<c r=\"{reference}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">"
                    );
                    push_xml_text(&mut self.rows, text);
                    self.rows.push_str("</t></is></c>");
                }
            }
        }
        self.rows.push_str("</row>");
    }
}

/// A workbook written as the smallest package Excel, LibreOffice, Numbers
/// and calamine all open: content types, two relationship parts, the
/// workbook, styles, and one part per sheet, in a zip. Text is stored inline
/// in its cell (`inlineStr`), which needs no shared-string table.
///
/// This replaced `umya-spreadsheet`, a full read-modify-write model of the
/// format (a megabyte of code, a dozen crates) used here for exactly this.
#[derive(Default)]
struct XlsxWorkbook {
    /// (sheet name, `<row>` XML), in tab order.
    sheets: Vec<(String, String)>,
}

impl XlsxWorkbook {
    /// The `.xlsx` package, as bytes.
    fn to_bytes(&self) -> Result<Vec<u8>, String> {
        use std::fmt::Write as _;
        let mut content_types = String::from(CONTENT_TYPES_HEAD);
        let mut workbook = String::from(WORKBOOK_HEAD);
        let mut workbook_rels = String::from(RELS_HEAD);
        for (idx, (name, _)) in self.sheets.iter().enumerate() {
            let n = idx + 1;
            let _ = write!(
                content_types,
                "<Override PartName=\"/xl/worksheets/sheet{n}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"
            );
            workbook.push_str("<sheet name=\"");
            push_xml_attr(&mut workbook, name);
            let _ = write!(workbook, "\" sheetId=\"{n}\" r:id=\"rId{n}\"/>");
            let _ = write!(
                workbook_rels,
                "<Relationship Id=\"rId{n}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{n}.xml\"/>"
            );
        }
        content_types.push_str("</Types>");
        workbook.push_str("</sheets></workbook>");
        let styles_id = self.sheets.len() + 1;
        let _ = write!(
            workbook_rels,
            "<Relationship Id=\"rId{styles_id}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/></Relationships>"
        );

        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut parts: Vec<(String, String)> = vec![
            ("[Content_Types].xml".to_string(), content_types),
            ("_rels/.rels".to_string(), ROOT_RELS.to_string()),
            ("xl/workbook.xml".to_string(), workbook),
            ("xl/_rels/workbook.xml.rels".to_string(), workbook_rels),
            ("xl/styles.xml".to_string(), STYLES.to_string()),
        ];
        for (idx, (_, rows)) in self.sheets.iter().enumerate() {
            parts.push((
                format!("xl/worksheets/sheet{}.xml", idx + 1),
                format!(
                    "{XML_DECLARATION}<worksheet xmlns=\"{MAIN_NS}\"><sheetData>{rows}</sheetData></worksheet>"
                ),
            ));
        }
        for (name, content) in parts {
            zip.start_file(name, options).map_err(|e| e.to_string())?;
            zip.write_all(content.as_bytes())
                .map_err(|e| e.to_string())?;
        }
        Ok(zip.finish().map_err(|e| e.to_string())?.into_inner())
    }
}

/// Escape `text` for a double-quoted XML attribute.
fn push_xml_attr(out: &mut String, text: &str) {
    let mut escaped = String::new();
    push_xml_text(&mut escaped, text);
    out.push_str(&escaped.replace('"', "&quot;"));
}

/// Escape `text` for an XML text node. Control characters other than tab,
/// newline and carriage return cannot appear in XML at all and are dropped.
fn push_xml_text(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
}

const XML_DECLARATION: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
const MAIN_NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";

const CONTENT_TYPES_HEAD: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n",
    "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">",
    "<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>",
    "<Default Extension=\"xml\" ContentType=\"application/xml\"/>",
    "<Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>",
    "<Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>",
);

const ROOT_RELS: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n",
    "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
    "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>",
    "</Relationships>"
);

const WORKBOOK_HEAD: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n",
    "<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" ",
    "xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">",
    "<sheets>",
);

const RELS_HEAD: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n",
    "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
);

/// The minimum Excel insists on: one font, the two reserved fills, one
/// border, one cell format.
const STYLES: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n",
    "<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">",
    "<fonts count=\"1\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts>",
    "<fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill>",
    "<fill><patternFill patternType=\"gray125\"/></fill></fills>",
    "<borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders>",
    "<cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>",
    "<cellXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/></cellXfs>",
    "<cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles>",
    "</styleSheet>"
);

fn column_names(cols: &Rc<RefCell<Vec<Value>>>) -> Result<Vec<String>, String> {
    cols.borrow()
        .iter()
        .map(|c| match c {
            Value::String(s) => Ok(s.to_string()),
            other => Err(format!(
                "Spreadsheet.excel_write() columns must be strings, got {}",
                other.type_name()
            )),
        })
        .collect()
}

/// One entry of the hash of sheets: `rows` alone, or
/// `{"rows": rows, "columns": [...]}`.
fn sheet_spec(name: String, value: &Value) -> Result<SheetSpec, String> {
    match value {
        Value::Array(rows) => Ok(SheetSpec {
            name,
            data: rows.clone(),
            columns: None,
        }),
        Value::Hash(options) => {
            let options = options.borrow();
            let lookup = |key: &str| {
                options
                    .get(&crate::interpreter::value::HashKey::String(key.into()))
                    .cloned()
            };
            if let Some(unknown) = options
                .keys()
                .map(|k| k.to_string())
                .find(|k| k != "rows" && k != "columns")
            {
                return Err(format!(
                    "Spreadsheet.excel_write() sheet \"{}\" has an unknown option \"{}\" (expected rows, columns)",
                    name, unknown
                ));
            }
            let data = match lookup("rows") {
                Some(Value::Array(rows)) => rows,
                Some(other) => {
                    return Err(format!(
                        "Spreadsheet.excel_write() sheet \"{}\" rows must be an array, got {}",
                        name,
                        other.type_name()
                    ))
                }
                None => {
                    return Err(format!(
                        "Spreadsheet.excel_write() sheet \"{}\" needs \"rows\"",
                        name
                    ))
                }
            };
            let columns = match lookup("columns") {
                None | Some(Value::Null) => None,
                Some(Value::Array(cols)) => Some(column_names(&cols)?),
                Some(other) => {
                    return Err(format!(
                        "Spreadsheet.excel_write() sheet \"{}\" columns must be an array, got {}",
                        name,
                        other.type_name()
                    ))
                }
            };
            Ok(SheetSpec {
                name,
                data,
                columns,
            })
        }
        other => Err(format!(
            "Spreadsheet.excel_write() sheet \"{}\" expects an array of rows, got {}",
            name,
            other.type_name()
        )),
    }
}

fn get_spreadsheet_class() -> Rc<Class> {
    thread_local! {
        static CLASS: Rc<Class> = build_spreadsheet_class();
    }
    CLASS.with(|c| c.clone())
}

fn build_spreadsheet_class() -> Rc<Class> {
    let mut static_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();

    static_methods.insert(
        "csv".to_string(),
        Rc::new(NativeFunction::new("Spreadsheet.csv", Some(1), |args| {
            let content = match &args[0] {
                Value::String(s) => s.clone(),
                _ => {
                    return Err(format!(
                        "Spreadsheet.csv() expects string, got {}",
                        args[0].type_name()
                    ))
                }
            };
            parse_csv_content(&content)
        })),
    );

    static_methods.insert(
        "csv_file".to_string(),
        Rc::new(NativeFunction::new(
            "Spreadsheet.csv_file",
            Some(1),
            |args| {
                let path = match &args[0] {
                    Value::String(s) => s.clone(),
                    _ => {
                        return Err(format!(
                            "Spreadsheet.csv_file() expects string path, got {}",
                            args[0].type_name()
                        ))
                    }
                };
                parse_csv_file(&path)
            },
        )),
    );

    static_methods.insert(
        "excel".to_string(),
        Rc::new(NativeFunction::new("Spreadsheet.excel", None, |args| {
            if args.is_empty() || args.len() > 2 {
                return Err(format!(
                    "Spreadsheet.excel() expects 1-2 arguments (path, sheet?), got {}",
                    args.len()
                ));
            }
            let path = match &args[0] {
                Value::String(s) => s.clone(),
                _ => {
                    return Err(format!(
                        "Spreadsheet.excel() expects string path, got {}",
                        args[0].type_name()
                    ))
                }
            };
            let sheet = match args.get(1) {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.to_string()),
                Some(other) => {
                    let got = other.type_name();
                    return Err(format!(
                        "Spreadsheet.excel() expects a sheet name, got {}",
                        got
                    ));
                }
            };
            parse_excel_file(&path, sheet.as_deref())
        })),
    );

    static_methods.insert(
        "excel_sheets".to_string(),
        Rc::new(NativeFunction::new(
            "Spreadsheet.excel_sheets",
            Some(1),
            |args| {
                let path = match &args[0] {
                    Value::String(s) => s.clone(),
                    _ => {
                        return Err(format!(
                            "Spreadsheet.excel_sheets() expects string path, got {}",
                            args[0].type_name()
                        ))
                    }
                };
                parse_excel_sheets(&path)
            },
        )),
    );

    static_methods.insert(
        "to_csv".to_string(),
        Rc::new(NativeFunction::new("Spreadsheet.to_csv", Some(1), |args| {
            let data = match &args[0] {
                Value::Array(arr) => arr.clone(),
                _ => {
                    return Err(format!(
                        "Spreadsheet.to_csv() expects array, got {}",
                        args[0].type_name()
                    ))
                }
            };
            to_csv_string(&data).map(|s| Value::String(s.into()))
        })),
    );

    static_methods.insert(
        "csv_write".to_string(),
        Rc::new(NativeFunction::new(
            "Spreadsheet.csv_write",
            Some(2),
            |args| {
                let data = match &args[0] {
                    Value::Array(arr) => arr.clone(),
                    _ => {
                        return Err(format!(
                            "Spreadsheet.csv_write() expects array as first argument, got {}",
                            args[0].type_name()
                        ))
                    }
                };
                let path = match &args[1] {
                    Value::String(s) => s.clone(),
                    _ => {
                        return Err(format!(
                        "Spreadsheet.csv_write() expects string path as second argument, got {}",
                        args[1].type_name()
                    ))
                    }
                };
                write_csv_file(&data, &path)
            },
        )),
    );

    static_methods.insert(
        "excel_write".to_string(),
        Rc::new(NativeFunction::new(
            "Spreadsheet.excel_write",
            None,
            |args| {
                if args.len() < 2 || args.len() > 3 {
                    return Err(format!(
                        "Spreadsheet.excel_write() expects 2-3 arguments (data, path, columns?), got {}",
                        args.len()
                    ));
                }
                let path = match &args[1] {
                    Value::String(s) => s.clone(),
                    _ => {
                        return Err(format!(
                        "Spreadsheet.excel_write() expects string path as second argument, got {}",
                        args[1].type_name()
                    ))
                    }
                };
                match &args[0] {
                    Value::Array(arr) => {
                        // Optional column list: order and selection of the keys.
                        let columns = match args.get(2) {
                            None | Some(Value::Null) => None,
                            Some(Value::Array(cols)) => Some(column_names(cols)?),
                            Some(other) => {
                                return Err(format!(
                                    "Spreadsheet.excel_write() expects an array of column names as third argument, got {}",
                                    other.type_name()
                                ))
                            }
                        };
                        write_excel_file(arr, &path, columns)
                    }
                    // Several sheets: name => rows, or name => {"rows", "columns"}.
                    Value::Hash(sheets) => {
                        if args.len() > 2 {
                            return Err("Spreadsheet.excel_write() with a hash of sheets takes no third argument; give each sheet its own {\"rows\": …, \"columns\": […]}".to_string());
                        }
                        let specs = sheets
                            .borrow()
                            .iter()
                            .map(|(name, value)| sheet_spec(name.to_string(), value))
                            .collect::<Result<Vec<SheetSpec>, String>>()?;
                        write_excel_workbook(specs, &path)
                    }
                    other => Err(format!(
                        "Spreadsheet.excel_write() expects an array of rows or a hash of sheets as first argument, got {}",
                        other.type_name()
                    )),
                }
            },
        )),
    );

    let spreadsheet_class = Class {
        name: "Spreadsheet".to_string(),
        superclass: None,
        native_static_methods: static_methods,
        native_methods: HashMap::new(),
        static_fields: Rc::new(RefCell::new(HashMap::new())),
        nested_classes: Rc::new(RefCell::new(HashMap::new())),
        ..Default::default()
    };

    Rc::new(spreadsheet_class)
}

pub fn register_spreadsheet_class(env: &mut Environment) {
    let class = get_spreadsheet_class();
    env.define("Spreadsheet".to_string(), Value::Class(class));
}

pub fn register_spreadsheet_builtins(env: &mut Environment) {
    register_spreadsheet_class(env);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::value::hash_from_pairs;

    fn row(pairs: &[(&str, Value)]) -> Value {
        hash_from_pairs(pairs.iter().map(|(k, v)| (k.to_string(), v.clone())))
    }

    /// A workbook of one sheet, its rows given as XML, read with a budget of
    /// `cells`. Its shared table holds one text, `shared`.
    fn read_rows(name: &str, rows: &str, cells: u64) -> Result<Value, String> {
        let text = |e: &dyn std::fmt::Display| e.to_string();
        let path = std::env::temp_dir().join(format!("soli_{}_{name}.xlsx", std::process::id()));
        let main = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
        let relations = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
        let package = "http://schemas.openxmlformats.org/package/2006/relationships";
        let mut archive = zip::ZipWriter::new(File::create(&path).map_err(|e| text(&e))?);
        for (part, content) in [
            (
                "_rels/.rels",
                format!(
                    r#"<Relationships xmlns="{package}"><Relationship Id="rId1" Type="{relations}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#
                ),
            ),
            (
                "xl/workbook.xml",
                format!(
                    r#"<workbook xmlns="{main}" xmlns:r="{relations}"><sheets><sheet name="S" sheetId="1" r:id="rId1"/></sheets></workbook>"#
                ),
            ),
            (
                "xl/_rels/workbook.xml.rels",
                format!(
                    r#"<Relationships xmlns="{package}"><Relationship Id="rId1" Type="{relations}/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#
                ),
            ),
            (
                "xl/sharedStrings.xml",
                format!(r#"<sst xmlns="{main}"><si><t>shared text, long enough</t></si></sst>"#),
            ),
            (
                "xl/worksheets/sheet1.xml",
                format!(r#"<worksheet xmlns="{main}"><sheetData>{rows}</sheetData></worksheet>"#),
            ),
        ] {
            archive
                .start_file(part, zip::write::SimpleFileOptions::default())
                .map_err(|e| text(&e))?;
            archive
                .write_all(content.as_bytes())
                .map_err(|e| text(&e))?;
        }
        archive.finish().map_err(|e| text(&e))?;
        let read = open_xlsx(&path.display().to_string(), "excel")
            .and_then(|mut workbook| read_sheet(&mut workbook, "S", "excel", &mut { cells }));
        std::fs::remove_file(&path).map_err(|e| text(&e))?;
        read
    }

    /// Two cells at the corners of a sheet: 17 billion cells if the rectangle
    /// between them is allocated, which ended the process.
    #[test]
    fn a_sheet_of_two_far_cells_is_refused_before_it_is_laid_out() {
        let corners = r#"<row r="1"><c r="A1"><v>1</v></c></row>
            <row r="1048576"><c r="XFD1048576"><v>1</v></c></row>"#;
        let error = read_rows("corners", corners, DEFAULT_MAX_WORKBOOK_CELLS).unwrap_err();
        assert!(error.contains("SOLI_SPREADSHEET_MAX_CELLS"), "{error}");
        // One place listed over and over is a small sheet and a long list.
        let again = r#"<row r="1"><c r="A1"><v>1</v></c></row>"#.repeat(50);
        let error = read_rows("again", &again, 20).unwrap_err();
        assert!(error.contains("SOLI_SPREADSHEET_MAX_CELLS"), "{error}");
    }

    /// Rows and cells out of order, a gap of a row and of a column, a text of
    /// the shared table, a place listed twice; first column B, first row 2.
    #[test]
    fn a_sheet_is_read_from_its_first_filled_cell() -> Result<(), String> {
        let rows = r#"
            <row r="5"><c r="C5" t="s"><v>0</v></c><c r="B5" t="b"><v>1</v></c></row>
            <row r="2"><c r="B2" t="inlineStr"><is><t>a</t></is></c><c r="C2" t="inlineStr"><is><t>b</t></is></c><c r="D2" t="inlineStr"><is><t>c</t></is></c></row>
            <row r="3"><c r="B3"><v>1</v></c><c r="B3"><v>2.5</v></c><c r="C3" t="s"><v>0</v></c></row>"#;
        let shared = || Value::String("shared text, long enough".into());
        let nil = || Value::Null;
        let expected = Value::Array(Rc::new(RefCell::new(vec![
            row(&[("a", Value::Float(2.5)), ("b", shared()), ("c", nil())]),
            row(&[("a", nil()), ("b", nil()), ("c", nil())]),
            row(&[("a", Value::Bool(true)), ("b", shared()), ("c", nil())]),
        ])));
        // Four rows of three: twelve cells, and no fewer.
        assert_eq!(read_rows("order", rows, 12)?, expected);
        assert!(read_rows("order", rows, 11).is_err());
        assert_eq!(
            read_rows("empty", "", 1)?,
            Value::Array(Rc::new(RefCell::new(Vec::new())))
        );
        Ok(())
    }

    /// The inflated cap holds for a workbook whose parts have their size after
    /// them, as LibreOffice writes them, and the size told is the real one.
    #[test]
    fn a_streamed_workbook_is_measured_from_its_directory() -> Result<(), String> {
        let text = |e: &dyn std::fmt::Display| e.to_string();
        let mut archive = zip::ZipWriter::new_stream(Vec::new());
        for part in ["xl/workbook.xml", "xl/worksheets/sheet1.xml"] {
            archive
                .start_file(part, zip::write::SimpleFileOptions::default())
                .map_err(|e| text(&e))?;
            archive.write_all(&[b' '; 1000]).map_err(|e| text(&e))?;
        }
        let bytes = archive.finish().map_err(|e| text(&e))?.into_inner();
        let mut file = tempfile::tempfile().map_err(|e| text(&e))?;
        file.write_all(&bytes).map_err(|e| text(&e))?;
        assert_eq!(inflated_size(&mut file, "excel", "streamed.xlsx")?, 2000);
        Ok(())
    }

    #[test]
    fn column_letters_go_past_z() {
        assert_eq!(column_letters(0), "A");
        assert_eq!(column_letters(25), "Z");
        assert_eq!(column_letters(26), "AA");
        assert_eq!(column_letters(27), "AB");
        assert_eq!(column_letters(701), "ZZ");
        assert_eq!(column_letters(702), "AAA");
    }

    #[test]
    fn excel_write_keeps_the_given_column_order_and_number_types() {
        let data = Rc::new(RefCell::new(vec![
            row(&[
                ("Montant", Value::Float(25.5)),
                ("N°", Value::String("00042".into())),
                ("Places", Value::Int(2)),
            ]),
            row(&[
                ("Montant", Value::Float(10.0)),
                ("N°", Value::String("43".into())),
            ]),
        ]));
        let dir = std::env::temp_dir().join(format!("soli_xlsx_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("order.xlsx");
        let columns = vec![
            "N°".to_string(),
            "Places".to_string(),
            "Montant".to_string(),
        ];
        write_excel_file(&data, path.to_str().unwrap(), Some(columns)).unwrap();

        let mut book: calamine::Xlsx<_> = calamine::open_workbook(&path).unwrap();
        let name = book.sheet_names().first().cloned().unwrap();
        let range = book.worksheet_range(&name).unwrap();
        let header: Vec<String> = range
            .rows()
            .next()
            .unwrap()
            .iter()
            .map(|c| c.to_string())
            .collect();
        assert_eq!(header, vec!["N°", "Places", "Montant"]);
        let first: Vec<&Data> = range.rows().nth(1).unwrap().iter().collect();
        assert_eq!(first[0], &Data::String("00042".into()));
        assert!(matches!(first[1], Data::Float(f) if *f == 2.0));
        assert!(matches!(first[2], Data::Float(f) if *f == 25.5));
        // A key missing from a row leaves its cell empty.
        let second: Vec<&Data> = range.rows().nth(2).unwrap().iter().collect();
        assert!(matches!(second[1], Data::Empty) || second[1] == &Data::String(String::new()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn duplicate_excel_headers_do_not_overwrite_cells() -> Result<(), Box<dyn std::error::Error>> {
        let mut sheet = XlsxSheet::new();
        sheet.row([Cell::Text("id"), Cell::Text("id")]);
        sheet.row([Cell::Number(1.0), Cell::Number(2.0)]);
        let book = XlsxWorkbook {
            sheets: vec![("Sheet".into(), sheet.rows)],
        };
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("duplicate.xlsx");
        std::fs::write(&path, book.to_bytes()?)?;
        let path = path.to_str().ok_or("invalid path")?;
        assert!(parse_excel_file(path, None).is_err_and(|e| e.contains("duplicate column")));
        assert!(parse_excel_sheets(path).is_err_and(|e| e.contains("duplicate column")));
        Ok(())
    }

    #[test]
    fn excel_write_writes_one_sheet_per_entry_in_order() {
        let dir = std::env::temp_dir().join(format!("soli_xlsx_multi_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("book.xlsx");
        let specs = vec![
            SheetSpec {
                name: "Clients & co".to_string(),
                data: Rc::new(RefCell::new(vec![row(&[(
                    "nom",
                    Value::String("Ada".into()),
                )])])),
                columns: None,
            },
            SheetSpec {
                name: "Commandes".to_string(),
                data: Rc::new(RefCell::new(vec![
                    row(&[("n", Value::Int(1)), ("total", Value::Float(9.5))]),
                    row(&[("n", Value::Int(2)), ("total", Value::Float(3.0))]),
                ])),
                columns: Some(vec!["total".to_string(), "n".to_string()]),
            },
        ];
        write_excel_workbook(specs, path.to_str().unwrap()).unwrap();

        let mut book: calamine::Xlsx<_> = calamine::open_workbook(&path).unwrap();
        assert_eq!(book.sheet_names(), vec!["Clients & co", "Commandes"]);
        let orders = book.worksheet_range("Commandes").unwrap();
        assert_eq!(orders.height(), 3);
        assert_eq!(orders.get((0, 0)), Some(&Data::String("total".into())));
        assert!(matches!(orders.get((1, 0)), Some(Data::Float(f)) if *f == 9.5));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn sheet_names_excel_would_refuse_are_rejected() {
        for bad in ["", "a/b", "x[1]", "'quoted'", "History", &"x".repeat(32)] {
            assert!(check_sheet_name(bad).is_err(), "{bad:?} should be refused");
        }
        assert!(check_sheet_name("Ventes 2026 — T1").is_ok());
        assert!(check_sheet_name(&"é".repeat(31)).is_ok());
    }

    #[test]
    fn a_csv_cell_cannot_shift_a_column_forge_a_row_or_run_a_formula() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("x,admin"), "\"x,admin\"");
        assert_eq!(csv_field("x\nroot,admin"), "\"x\nroot,admin\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(
            csv_field("=HYPERLINK(\"http://evil\")"),
            "\"'=HYPERLINK(\"\"http://evil\"\")\""
        );
        assert_eq!(csv_field("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(csv_field("+cmd|x"), "'+cmd|x");
        // Numbers stay numbers.
        assert_eq!(csv_field("-12.5"), "-12.5");
        assert_eq!(csv_field("+3"), "+3");
        assert_eq!(csv_field(""), "");
    }
}
