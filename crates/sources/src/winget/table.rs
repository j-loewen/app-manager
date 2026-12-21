//! Parser for the fixed-width tables printed by `winget list`, `upgrade` and
//! `search`. Column positions come from the header line above the `---`
//! separator, so localized headers work too. Wide (CJK) characters count as
//! two columns, as WinGet counts them.

/// A parsed table: one `Vec<String>` per data row, one cell per column.
#[derive(Debug, Default, PartialEq)]
pub struct Table {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

fn char_width(c: char) -> usize {
    let cp = c as u32;
    let wide = matches!(cp,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF |
        0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF |
        0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1F64F |
        0x1F900..=0x1F9FF | 0x20000..=0x3FFFD);
    if wide { 2 } else { 1 }
}

/// The characters of a line with the display column each one starts at.
fn columns(line: &str) -> Vec<(usize, char)> {
    let mut col = 0;
    line.chars()
        .map(|c| {
            let start = col;
            col += char_width(c);
            (start, c)
        })
        .collect()
}

/// The visible text of a line: spinners and progress bars are overwritten
/// with `\r`, so only the part after the last `\r` counts.
fn visible(line: &str) -> &str {
    let line = line.trim_end_matches('\r');
    match line.rfind('\r') {
        Some(i) => &line[i + 1..],
        None => line,
    }
}

fn is_separator(line: &str) -> bool {
    let t = line.trim();
    t.len() >= 10 && t.chars().all(|c| c == '-' || c == '─')
}

/// Text of `cells` between display columns `start` (inclusive) and `end`.
fn slice(cells: &[(usize, char)], start: usize, end: Option<usize>) -> String {
    cells
        .iter()
        .filter(|(col, _)| *col >= start && end.is_none_or(|e| *col < e))
        .map(|(_, c)| *c)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Parses the first table in `output`.
pub fn parse(output: &str) -> Table {
    let lines: Vec<&str> = output.split('\n').map(visible).collect();
    let Some(sep) = lines.iter().position(|l| is_separator(l)) else {
        return Table::default();
    };
    let Some(header) = sep.checked_sub(1).map(|i| lines[i]) else {
        return Table::default();
    };
    let header_cells = columns(header);

    let data: Vec<Vec<(usize, char)>> =
        lines[sep + 1..].iter().take_while(|l| !l.trim().is_empty() && !is_separator(l)).map(|l| columns(l)).collect();

    // Candidate column starts: a non-space after a space in the header.
    let mut starts = vec![0usize];
    for w in header_cells.windows(2) {
        if w[0].1 == ' ' && w[1].1 != ' ' {
            starts.push(w[1].0);
        }
    }
    // A real column boundary has a space (or nothing) right before it in
    // every data row; a space inside a header like "Versión disponible" does not.
    starts.retain(|&s| s == 0 || data.iter().all(|row| char_at(row, s - 1).is_none_or(|c| c == ' ')));

    let headers = (0..starts.len()).map(|i| slice(&header_cells, starts[i], starts.get(i + 1).copied())).collect();
    let rows = data
        .iter()
        .map(|row| (0..starts.len()).map(|i| slice(row, starts[i], starts.get(i + 1).copied())).collect())
        .collect();
    Table { headers, rows }
}

/// The character covering display column `col`, if the row is that long.
fn char_at(row: &[(usize, char)], col: usize) -> Option<char> {
    row.iter().find(|(start, c)| *start <= col && col < *start + char_width(*c)).map(|(_, c)| *c)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a table the way WinGet pads it: every column `widths[i]` wide.
    fn table(widths: &[usize], rows: &[&[&str]]) -> String {
        let line = |cells: &[&str]| {
            let mut out = String::new();
            for (i, cell) in cells.iter().enumerate() {
                out.push_str(cell);
                if i + 1 < cells.len() {
                    let w: usize = cell.chars().map(char_width).sum();
                    out.push_str(&" ".repeat(widths[i].saturating_sub(w).max(1)));
                }
            }
            out.trim_end().to_string()
        };
        let mut out = line(rows[0]) + "\r\n";
        out += &"-".repeat(widths.iter().sum::<usize>() + 6);
        out += "\r\n";
        for r in &rows[1..] {
            out += &line(r);
            out += "\r\n";
        }
        out
    }

    #[test]
    fn english_list_with_spinner_prefix() {
        let body = table(
            &[21, 68, 15, 11],
            &[
                &["Name", "Id", "Version", "Available", "Source"],
                &[
                    "3D Viewer",
                    "MSIX\\Microsoft.Microsoft3DViewer_7.2602.8012.0_x64__8wekyb3d8bbwe",
                    "7.2602.8012.0",
                    "",
                    "",
                ],
                &["Affinity", "Canva.Affinity", "3.2.3.4646", "3.3.4.5118", "winget"],
                &["AlbumCraft", "ARP\\Machine\\X64\\{8719657C-5C5F-431B-897D-CD40BCA066F0}", "1.2.0", "", ""],
                &["Magpie", "newdee.Magpie", "0.6.0", "0.6.18", "winget"],
            ],
        );
        let out = format!("   - \r   \\ \r{}\r{body}", " ".repeat(80));
        let t = parse(&out);
        assert_eq!(t.headers, vec!["Name", "Id", "Version", "Available", "Source"]);
        assert_eq!(t.rows.len(), 4);
        assert_eq!(t.rows[1], vec!["Affinity", "Canva.Affinity", "3.2.3.4646", "3.3.4.5118", "winget"]);
        assert_eq!(t.rows[3], vec!["Magpie", "newdee.Magpie", "0.6.0", "0.6.18", "winget"]);
        assert_eq!(t.rows[2][1], "ARP\\Machine\\X64\\{8719657C-5C5F-431B-897D-CD40BCA066F0}");
        assert_eq!(t.rows[0][3], "");
    }

    #[test]
    fn german_headers() {
        let out = table(
            &[12, 16, 9, 10],
            &[
                &["Name", "ID", "Version", "Verfügbar", "Quelle"],
                &["Git", "Git.Git", "2.44.0", "2.47.1", "winget"],
                &["Notepad++", "Notepad++.Note", "8.6.4", "", "winget"],
            ],
        );
        let t = parse(&out);
        assert_eq!(t.headers, vec!["Name", "ID", "Version", "Verfügbar", "Quelle"]);
        assert_eq!(t.rows[0], vec!["Git", "Git.Git", "2.44.0", "2.47.1", "winget"]);
        assert_eq!(t.rows[1][3], "");
        assert_eq!(t.rows[1][4], "winget");
    }

    #[test]
    fn header_with_space_inside() {
        let out =
            table(&[15, 15], &[&["Package Name", "Id", "Version"], &["Microsoft Edge", "Microsoft.Edge", "131.0"]]);
        let t = parse(&out);
        // "Name" is not a column: "Microsoft Edge" runs across that position.
        assert_eq!(t.headers, vec!["Package Name", "Id", "Version"]);
        assert_eq!(t.rows[0], vec!["Microsoft Edge", "Microsoft.Edge", "131.0"]);
    }

    #[test]
    fn wide_characters_and_truncation() {
        let out = table(
            &[15, 20],
            &[
                &["Name", "Id", "Version"],
                &["微信", "Tencent.WeChat", "3.9.12"],
                &["Very long nam…", "Some.Very.Long.Id…", "1.0"],
            ],
        );
        let t = parse(&out);
        assert_eq!(t.rows[0], vec!["微信", "Tencent.WeChat", "3.9.12"]);
        assert_eq!(t.rows[1][1], "Some.Very.Long.Id…");
    }

    #[test]
    fn footer_and_no_table() {
        let mut out = table(
            &[6, 8, 8, 10],
            &[&["Name", "Id", "Version", "Available", "Source"], &["Git", "Git.Git", "2.44.0", "2.47.1", "winget"]],
        );
        out += "\r\n1 upgrades available.\r\n";
        assert_eq!(parse(&out).rows.len(), 1);
        assert_eq!(parse("No installed package found matching input criteria."), Table::default());
    }
}
