# csv

CSV parse/write with RFC 4180 quoting. `parse_record(line) -> Vec<String>`, `format_record(&fields) -> String`. One record per call (embedded newlines in quoted fields are not supported across calls).
