// Ferra module loader — Phase 7.
//
// `mod foo;` in a file loads `foo.fer` from the same directory as
// that file (relative to the source file, never to the working
// directory), and `mod` items inside the loaded file resolve
// relative to *its* directory. The loader merges every loaded file
// into one flat `Program` (the later passes see a single namespace:
// item names must be unique across the whole program) and records
// each item's module + `pub` flag in `Program::visibility`, which
// the type checker enforces — a non-`pub` item is visible only
// inside its own module.
//
// Rules:
// - A module is loaded at most once, even if several files declare
//   `mod foo;` for it.
// - A circular `mod` chain is an error naming the files involved.
// - A missing module file is an error naming the path looked for.

use crate::ast::{Item, ItemVis, Program};
use crate::lexer;
use crate::parser;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Load the program rooted at `root` (usually the file on the
/// command line), resolving every `mod foo;` recursively.
pub fn load_program(root: &Path) -> Result<Program, String> {
    let root_canon = fs::canonicalize(root)
        .map_err(|e| format!("error: cannot read {}: {e}", root.display()))?;
    let mut loader = Loader {
        loading: Vec::new(),
        loaded: HashSet::new(),
        items: Vec::new(),
        visibility: HashMap::new(),
    };
    loader.load_file(&root_canon, "")?;
    Ok(Program {
        items: loader.items,
        visibility: loader.visibility,
        trait_impls: Vec::new(),
    })
}

struct Loader {
    /// Files currently being loaded, outermost first (cycle check).
    loading: Vec<PathBuf>,
    /// Files already merged (loaded at most once).
    loaded: HashSet<PathBuf>,
    /// Merged items, root file first.
    items: Vec<Item>,
    /// Item name -> (module, `pub`), for the type checker.
    visibility: HashMap<String, ItemVis>,
}

impl Loader {
    fn load_file(&mut self, path: &Path, module: &str) -> Result<(), String> {
        if self.loading.iter().any(|p| p == path) {
            let mut chain: Vec<String> = self
                .loading
                .iter()
                .map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned())
                .collect();
            chain.push(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            );
            return Err(format!(
                "error: circular module dependency: {}",
                chain.join(" -> ")
            ));
        }
        if self.loaded.contains(path) {
            return Ok(());
        }
        self.loading.push(path.to_path_buf());
        let result = self.load_file_inner(path, module);
        self.loading.pop();
        if result.is_ok() {
            self.loaded.insert(path.to_path_buf());
        }
        result
    }

    fn load_file_inner(&mut self, path: &Path, module: &str) -> Result<(), String> {
        let src = fs::read_to_string(path)
            .map_err(|e| format!("error: cannot read {}: {e}", path.display()))?;
        let tokens = lexer::lex(&src)
            .map_err(|e| format!("{e} in {}", path.display()))?;
        let prog = parser::parse_tokens(tokens)
            .map_err(|e| format!("{e} in {}", path.display()))?;
        // This file's own items first (root file first overall),
        // then its submodules.
        for item in &prog.items {
            if let Item::Mod { .. } = item {
                continue;
            }
            // Phase 8: an `impl` block records visibility per
            // method, under the generated free-function name.
            if let Item::Impl {
                target, methods, ..
            } = item
            {
                for m in methods {
                    let mangled = crate::ast::method_fn_name(target, &m.name);
                    if let Some(vis) = prog.visibility.get(&mangled) {
                        self.visibility.insert(
                            mangled,
                            ItemVis {
                                module: module.to_string(),
                                public: vis.public,
                            },
                        );
                    }
                }
                self.items.push(item.clone());
                continue;
            }
            let name = item_name(item);
            if let Some(vis) = prog.visibility.get(name) {
                self.visibility.insert(
                    name.to_string(),
                    ItemVis {
                        module: module.to_string(),
                        public: vis.public,
                    },
                );
            }
            self.items.push(item.clone());
        }
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        for item in &prog.items {
            if let Item::Mod { name, line } = item {
                let sub_path = dir.join(format!("{name}.fer"));
                let sub_canon = fs::canonicalize(&sub_path).map_err(|_| {
                    format!(
                        "error: cannot find module `{name}` (looked for {}) at {}:{}:{}",
                        sub_path.display(),
                        path.display(),
                        line,
                        1
                    )
                })?;
                let sub_module = if module.is_empty() {
                    name.clone()
                } else {
                    format!("{module}::{name}")
                };
                self.load_file(&sub_canon, &sub_module)?;
            }
        }
        Ok(())
    }
}

fn item_name(item: &Item) -> &str {
    match item {
        Item::Fn(f) => &f.name,
        Item::Struct(s) => &s.name,
        Item::Enum(e) => &e.name,
        Item::Const(c) => &c.name,
        Item::Mod { name, .. } => name,
        // `impl` items are handled per-method above; `trait`
        // declarations carry their own name.
        Item::Impl { .. } => "impl",
        Item::Trait { name, .. } => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp dir with `main.fer` + `utils.fer`, as the loader sees them.
    fn write_fixture(dir: &Path, main_src: &str, utils_src: &str) -> PathBuf {
        let _ = fs::create_dir_all(dir);
        let main = dir.join("main.fer");
        let utils = dir.join("utils.fer");
        fs::write(&main, main_src).unwrap();
        fs::write(&utils, utils_src).unwrap();
        main
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "ferra-mod-{}-{}",
            std::process::id(),
            tag
        ))
    }

    #[test]
    fn loads_pub_fn_from_submodule() {
        let dir = tmp_dir("pub");
        let main = write_fixture(
            &dir,
            "mod utils;\nfn main() { let x = greet(); println!(\"{}\", x); }\n",
            "pub fn greet() -> i32 { 7 }\nfn secret() -> i32 { 8 }\n",
        );
        let prog = load_program(&main).unwrap();
        assert_eq!(prog.items.len(), 3); // main + greet + secret
        assert_eq!(prog.visibility["greet"].module, "utils");
        assert!(prog.visibility["greet"].public);
        assert_eq!(prog.visibility["secret"].module, "utils");
        assert!(!prog.visibility["secret"].public);
        assert_eq!(prog.visibility["main"].module, "");
        assert!(!prog.visibility["main"].public);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_module_is_an_error() {
        let dir = tmp_dir("missing");
        let _ = fs::create_dir_all(&dir);
        let main = dir.join("main.fer");
        fs::write(&main, "mod nope;\nfn main() {}\n").unwrap();
        let err = load_program(&main).unwrap_err();
        assert!(err.contains("cannot find module `nope`"), "{err}");
        assert!(err.contains("nope.fer"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn circular_modules_are_an_error() {
        let dir = tmp_dir("cycle");
        let _ = fs::create_dir_all(&dir);
        let a = dir.join("a.fer");
        let b = dir.join("b.fer");
        fs::write(&a, "mod b;\nfn fa() {}\n").unwrap();
        fs::write(&b, "mod a;\nfn fb() {}\n").unwrap();
        let err = load_program(&a).unwrap_err();
        assert!(err.contains("circular module dependency"), "{err}");
        assert!(err.contains("a.fer"), "{err}");
        assert!(err.contains("b.fer"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn module_loaded_once() {
        let dir = tmp_dir("once");
        let _ = fs::create_dir_all(&dir);
        let main = dir.join("main.fer");
        let sub = dir.join("sub.fer");
        let utils = dir.join("utils.fer");
        fs::write(&main, "mod utils;\nmod sub;\nfn main() {}\n").unwrap();
        fs::write(&sub, "mod utils;\nfn fs() {}\n").unwrap();
        fs::write(&utils, "pub fn g() -> i32 { 1 }\n").unwrap();
        let prog = load_program(&main).unwrap();
        // main + fs + g (utils merged once, not twice).
        assert_eq!(prog.items.len(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_module_resolves_relative_to_its_own_dir() {
        // main.fer declares `mod sub;` -> dir/sub.fer; sub.fer
        // declares `mod inner;` -> dir/inner.fer (the directory of
        // sub.fer, not of main.fer).
        let dir = tmp_dir("nested");
        let _ = fs::create_dir_all(&dir);
        let main = dir.join("main.fer");
        fs::write(&main, "mod sub;\nfn main() {}\n").unwrap();
        fs::write(&dir.join("sub.fer"), "mod inner;\nfn fs() {}\n").unwrap();
        fs::write(&dir.join("inner.fer"), "pub fn gi() -> i32 { 2 }\n").unwrap();
        let prog = load_program(&main).unwrap();
        assert_eq!(prog.items.len(), 3);
        assert_eq!(prog.visibility["gi"].module, "sub::inner");
        assert!(prog.visibility["gi"].public);
        let _ = fs::remove_dir_all(&dir);
    }
}
