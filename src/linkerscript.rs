// v3.1.0: the `--linker-script` subset (docs/design/V3.1.md §1.6).
//
// Supported:
//   ENTRY(_start) / ENTRY(kernel_main)
//   SECTIONS {
//     .text <addr> : { *(.text) }
//     .rodata : { *(.rodata) }
//     .data : { *(.data) }
//     .bss : { *(.bss) }
//   }
//   __ferra_heap_start = .;             (end of the image)
//   __ferra_heap_end = . + <size>;     (heap_start + size)
//   __ferra_heap_start = <addr>;       (absolute address)
//   __ferra_stack_top = .;             (end of .bss)
//   __ferra_stack_top = . + <size>;    (bss start + size)
//
// Anything else (KEEP, ALIGN, AT, PHDRS, MEMORY, other sections,
// other symbols, other input patterns) is a compile error naming
// the directive.

/// The parsed linker script (all fields optional — the defaults
/// in `FreestandingOpts` apply where the script says nothing).
#[derive(Debug, Clone, Default)]
pub struct LinkerScript {
    pub entry: Option<String>,
    pub text_addr: Option<u64>,
    pub heap_start: Option<u64>,
    pub heap_size: Option<u64>,
    pub stack_size: Option<u64>,
}

fn parse_number(s: &str) -> Option<u64> {
    let (s, mult) = if let Some(rest) = s.strip_suffix(['K', 'k']) {
        (rest, 1024u64)
    } else if let Some(rest) = s.strip_suffix(['M', 'm']) {
        (rest, 1024 * 1024)
    } else if let Some(rest) = s.strip_suffix(['G', 'g']) {
        (rest, 1024 * 1024 * 1024)
    } else {
        (s, 1)
    };
    let v = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()?
    } else {
        s.parse::<u64>().ok()?
    };
    Some(v.checked_mul(mult)?)
}

fn tokenize(text: &str) -> Result<Vec<String>, String> {
    let mut toks = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        // `/* ... */` comments.
        if c == '/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let mut j = i + 2;
            while j + 1 < bytes.len()
                && !(bytes[j] == b'*' && bytes[j + 1] == b'/')
            {
                j += 1;
            }
            if j + 1 >= bytes.len() {
                return Err("linker script: unterminated comment".to_string());
            }
            i = j + 2;
            continue;
        }
        if "(){};:=+*,".contains(c) {
            toks.push(c.to_string());
            i += 1;
            continue;
        }
        // A `.` followed by a letter starts a section name
        // (`.text`); a lone `.` is the location token (`= .;`).
        if c == '.' && i + 1 < bytes.len() && (bytes[i + 1] as char).is_ascii_alphabetic() {
            // Fall through to the word branch below.
        } else if c == '.' {
            toks.push(".".to_string());
            i += 1;
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-' {
            let mut j = i;
            while j < bytes.len() {
                let d = bytes[j] as char;
                if d.is_ascii_alphanumeric() || d == '_' || d == '.' || d == '-' {
                    j += 1;
                } else {
                    break;
                }
            }
            toks.push(text[i..j].to_string());
            i = j;
            continue;
        }
        return Err(format!(
            "linker script: unexpected character '{c}'"
        ));
    }
    Ok(toks)
}

struct Parser {
    toks: Vec<String>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&str> {
        self.toks.get(self.pos).map(|s| s.as_str())
    }

    fn next(&mut self) -> Option<String> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn expect(&mut self, tok: &str) -> Result<(), String> {
        match self.next() {
            Some(t) if t == tok => Ok(()),
            Some(t) => Err(format!(
                "linker script: expected '{tok}', found '{t}'"
            )),
            None => Err(format!(
                "linker script: expected '{tok}', found end of file"
            )),
        }
    }

    fn parse(&mut self) -> Result<LinkerScript, String> {
        let mut out = LinkerScript::default();
        while let Some(tok) = self.peek() {
            match tok {
                "ENTRY" => {
                    self.next();
                    self.expect("(")?;
                    let name = self.next().ok_or_else(|| {
                        "linker script: ENTRY needs a symbol".to_string()
                    })?;
                    if name != "_start" && name != "kernel_main" {
                        return Err(format!(
                            "linker script: ENTRY must be _start or kernel_main, not '{name}'"
                        ));
                    }
                    out.entry = Some(name);
                    self.expect(")")?;
                }
                "SECTIONS" => {
                    self.next();
                    self.expect("{")?;
                    self.parse_sections(&mut out)?;
                    self.expect("}")?;
                }
                "__ferra_heap_start" | "__ferra_heap_end"
                | "__ferra_stack_top" => {
                    let name = self.next().unwrap();
                    self.expect("=")?;
                    self.parse_assignment(&mut out, &name)?;
                    self.expect(";")?;
                }
                other => {
                    return Err(format!(
                        "linker script: unsupported directive '{other}' (only ENTRY, SECTIONS and __ferra_heap_start / __ferra_heap_end / __ferra_stack_top assignments are supported)"
                    ));
                }
            }
        }
        Ok(out)
    }

    fn parse_sections(&mut self, out: &mut LinkerScript) -> Result<(), String> {
        loop {
            let Some(tok) = self.peek() else {
                return Err(
                    "linker script: unterminated SECTIONS block".to_string()
                );
            };
            if tok == "}" {
                return Ok(());
            }
            // A section: `.text [addr] : { *(.text) }`.
            let name = self.next().unwrap();
            if !matches!(name.as_str(), ".text" | ".rodata" | ".data" | ".bss") {
                return Err(format!(
                    "linker script: unsupported section '{name}' (only .text, .rodata, .data and .bss are supported)"
                ));
            }
            // Optional address (a number, or a `.`-relative one we
            // do not support).
            if let Some(t) = self.peek() {
                if t != ":" && t != "{" {
                    let addr = parse_number(t).ok_or_else(|| {
                        format!(
                            "linker script: bad address '{t}' for section '{name}'"
                        )
                    })?;
                    if name == ".text" {
                        out.text_addr = Some(addr);
                    } else {
                        return Err(format!(
                            "linker script: an address is only supported for .text, not '{name}'"
                        ));
                    }
                    self.next();
                }
            }
            self.expect(":")?;
            self.expect("{")?;
            // `*(.text)` — the section's own input pattern only.
            self.expect("*")?;
            self.expect("(")?;
            let pat = self.next().ok_or_else(|| {
                "linker script: expected an input section pattern".to_string()
            })?;
            if pat != name {
                return Err(format!(
                    "linker script: section '{name}' must contain '*({name})', not '*({pat})'"
                ));
            }
            self.expect(")")?;
            self.expect("}")?;
        }
    }

    /// `= .;` / `= . + <size>;` / `= <addr>;` after a symbol name.
    fn parse_assignment(
        &mut self,
        out: &mut LinkerScript,
        name: &str,
    ) -> Result<(), String> {
        match self.peek() {
            Some(".") => {
                self.next();
                match self.peek() {
                    Some("+") => {
                        self.next();
                        let size_s = self.next().ok_or_else(|| {
                            format!(
                                "linker script: '{name} = . +' needs a size"
                            )
                        })?;
                        let size = parse_number(&size_s).ok_or_else(|| {
                            format!(
                                "linker script: bad size '{size_s}' for '{name}'"
                            )
                        })?;
                        match name {
                            "__ferra_heap_end" => out.heap_size = Some(size),
                            "__ferra_stack_top" => out.stack_size = Some(size),
                            _ => {
                                return Err(format!(
                                    "linker script: '{name} = . + <size>' is only supported for __ferra_heap_end and __ferra_stack_top"
                                ))
                            }
                        }
                    }
                    _ => {
                        // `= .;` — the default (end of image / end
                        // of .bss); nothing to record.
                    }
                }
            }
            Some(t) => {
                let addr = parse_number(t).ok_or_else(|| {
                    format!(
                        "linker script: bad value '{t}' for '{name}'"
                    )
                })?;
                if name != "__ferra_heap_start" {
                    return Err(format!(
                        "linker script: an absolute address is only supported for __ferra_heap_start, not '{name}'"
                    ));
                }
                out.heap_start = Some(addr);
                self.next();
            }
            None => {
                return Err(format!(
                    "linker script: assignment to '{name}' needs a value"
                ));
            }
        }
        Ok(())
    }
}

/// Parse a linker script file's contents.
pub fn parse_linker_script(text: &str) -> Result<LinkerScript, String> {
    let toks = tokenize(text)?;
    Parser { toks, pos: 0 }.parse()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_script() {
        let s = parse_linker_script(
            "ENTRY(_start)\nSECTIONS {\n  .text 0x100000 : { *(.text) }\n  .rodata : { *(.rodata) }\n  .data : { *(.data) }\n  .bss : { *(.bss) }\n}\n__ferra_heap_start = .;\n__ferra_heap_end = . + 16M;\n__ferra_stack_top = .;\n",
        )
        .unwrap();
        assert_eq!(s.entry.as_deref(), Some("_start"));
        assert_eq!(s.text_addr, Some(0x100000));
        assert_eq!(s.heap_size, Some(16 * 1024 * 1024));
    }

    #[test]
    fn rejects_unknown_directives() {
        assert!(parse_linker_script("MEMORY { }").is_err());
        assert!(parse_linker_script("KEEP(*)").is_err());
        assert!(parse_linker_script("__foo = .;").is_err());
        assert!(parse_linker_script(
            "SECTIONS { .text : { *(.foo) } }"
        )
        .is_err());
    }
}
