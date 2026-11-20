use proc_macro::TokenStream;
use proc_macro2::{Ident, Span, TokenStream as TokenStream2};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::{env, fs, io};
use syn::parse::{Parse, ParseStream};
use syn::token::Comma;
use syn::{parse_macro_input, LitStr};

#[allow(dead_code)]
enum Error {
    Io(io::Error),
    Utf8(OsString),
    Empty,
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Error::Io(err)
    }
}

type Result<T> = std::result::Result<T, Error>;

struct Args {
    path: LitStr,
    template: LitStr,
}

impl Parse for Args {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let path: LitStr = input.parse()?;
        input.parse::<Comma>()?;
        let template: LitStr = input.parse()?;

        Ok(Args { path, template })
    }
}

#[proc_macro]
pub fn template(input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(input as Args);
    let path = args.path.value();
    let template = args.template.value();

    let dir = match env::var_os("CARGO_MANIFEST_DIR") {
        Some(manifest_dir) => PathBuf::from(manifest_dir).join(path),
        None => PathBuf::from(path),
    };

    if let Ok(file_names) = list_source_files(dir) {
        let x: TokenStream2 = file_names
            .into_iter()
            .map(to_module_name)
            .map(|module_name| {
                template
                    .replace("{}", &module_name)
                    .parse::<TokenStream2>()
                    .unwrap()
            })
            .collect();
        return TokenStream::from(x);
    }
    "".parse().unwrap()
}

fn to_module_name(name: String) -> String {
    let mut module_name = name.replace('-', "_");
    if module_name.starts_with(|ch: char| ch.is_ascii_digit()) {
        module_name.insert(0, '_');
    }

    Ident::new(&module_name, Span::call_site()).to_string()
}

fn list_source_files<P: AsRef<Path>>(dir: P) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let mut failures = Vec::new();

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }

        let file_name = entry.file_name();
        if file_name == "mod.rs" || file_name == "lib.rs" || file_name == "main.rs" {
            continue;
        }

        let path = Path::new(&file_name);
        if path.extension() == Some(OsStr::new("rs")) {
            match file_name.into_string() {
                Ok(mut utf8) => {
                    utf8.truncate(utf8.len() - ".rs".len());
                    names.push(utf8);
                }
                Err(non_utf8) => {
                    failures.push(non_utf8);
                }
            }
        }
    }

    failures.sort();
    if let Some(failure) = failures.into_iter().next() {
        return Err(Error::Utf8(failure));
    }

    if names.is_empty() {
        return Err(Error::Empty);
    }

    names.sort();
    Ok(names)
}
