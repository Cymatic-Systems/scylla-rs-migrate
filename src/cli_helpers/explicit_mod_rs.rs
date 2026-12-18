//! Editing the explicit-mode `define_migrations![...]` list in a migrations `mod.rs`.

#[derive(Debug)]
pub(crate) enum ModRsUpdateError {
    ParseFile(String),
    ParseArguments(String),
    NoInvocation,
    MultipleInvocations(usize),
    DiscoveryMode,
    AlreadyPresent(String),
}

impl std::fmt::Display for ModRsUpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ParseFile(e) => write!(f, "failed to parse mod.rs: {e}"),
            Self::ParseArguments(e) => write!(f, "malformed define_migrations! arguments: {e}"),
            Self::NoInvocation => write!(f, "no define_migrations! invocation found in mod.rs"),
            Self::MultipleInvocations(n) => write!(
                f,
                "{n} define_migrations! invocations found in mod.rs; there must be exactly one"
            ),
            Self::DiscoveryMode => write!(
                f,
                "mod.rs uses discovery mode; files are picked up automatically"
            ),
            Self::AlreadyPresent(m) => {
                write!(f, "'{m}' is already listed in define_migrations!")
            }
        }
    }
}

/// Parses `content` as Rust source, finds the single `define_migrations![]` invocation,
/// inserts `new_module` in sorted order, and returns the updated canonical file content.
///
/// Returns `Err` if:
/// - the file cannot be parsed as Rust
/// - there are zero or more than one `define_migrations!` invocations
/// - the invocation is in discovery (string literal) mode
/// - `new_module` is already in the list
/// - the token stream inside the invocation is not a valid comma-separated identifier list
pub(crate) fn update_explicit_mod_rs(content: &str, new_module: &str) -> Result<String, ModRsUpdateError> {
    let file =
        syn::parse_file(content).map_err(|e| ModRsUpdateError::ParseFile(e.to_string()))?;

    let found: Vec<&syn::ItemMacro> = file
        .items
        .iter()
        .filter_map(|item| {
            let syn::Item::Macro(m) = item else {
                return None;
            };
            let last = m.mac.path.segments.last()?;
            if last.ident == "define_migrations" { Some(m) } else { None }
        })
        .collect();

    match found.len() {
        0 => return Err(ModRsUpdateError::NoInvocation),
        1 => {}
        n => return Err(ModRsUpdateError::MultipleInvocations(n)),
    }

    let tokens = found[0].mac.tokens.clone();

    if let Some(proc_macro2::TokenTree::Literal(_)) = tokens.clone().into_iter().next() {
        return Err(ModRsUpdateError::DiscoveryMode);
    }

    let existing = syn::parse::Parser::parse2(
        syn::punctuated::Punctuated::<syn::Ident, syn::Token![,]>::parse_terminated,
        tokens,
    )
    .map_err(|e| ModRsUpdateError::ParseArguments(e.to_string()))?;

    let mut idents: Vec<String> = existing.iter().map(ToString::to_string).collect();

    if idents.iter().any(|s| s == new_module) {
        return Err(ModRsUpdateError::AlreadyPresent(new_module.to_owned()));
    }

    idents.push(new_module.to_owned());
    idents.sort();

    Ok(render_explicit_mod_rs(&idents))
}

fn render_explicit_mod_rs(idents: &[String]) -> String {
    if idents.is_empty() {
        return "scylla_rs_migrate::define_migrations![];\n".to_owned();
    }
    let mut out = "scylla_rs_migrate::define_migrations![\n".to_owned();
    for id in idents {
        out.push_str(&format!("    {id},\n"));
    }
    out.push_str("];\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_module_in_sorted_order() {
        // Given
        let content = "scylla_rs_migrate::define_migrations![v202411201530_create_users];\n";

        // When
        let result = update_explicit_mod_rs(content, "v202411201531_add_email").unwrap();

        // Then
        assert!(
            result.find("v202411201530_create_users").unwrap()
                < result.find("v202411201531_add_email").unwrap()
        );
    }

    #[test]
    fn inserts_between_existing_entries_by_sort_order() {
        // Given
        let content = "scylla_rs_migrate::define_migrations![\n    v202411201530_create_foo,\n    v202411201532_create_baz,\n];\n";

        // When
        let result = update_explicit_mod_rs(content, "v202411201531_create_bar").unwrap();

        // Then
        let pos1 = result.find("v202411201530_create_foo").unwrap();
        let pos2 = result.find("v202411201531_create_bar").unwrap();
        let pos3 = result.find("v202411201532_create_baz").unwrap();
        assert!(pos1 < pos2 && pos2 < pos3);
    }

    #[test]
    fn inserts_into_empty_list() {
        // Given
        let content = "scylla_rs_migrate::define_migrations![];\n";

        // When
        let result = update_explicit_mod_rs(content, "v202411201530_create_users").unwrap();

        // Then
        assert!(result.contains("v202411201530_create_users"));
    }

    #[test]
    fn renders_canonical_multiline_format() {
        // Given
        let idents = vec![
            "v202411201530_create_foo".to_owned(),
            "v202411201531_create_bar".to_owned(),
            "v202411201532_create_baz".to_owned(),
        ];

        // When
        let rendered = render_explicit_mod_rs(&idents);

        // Then
        assert_eq!(
            rendered,
            "scylla_rs_migrate::define_migrations![\n    v202411201530_create_foo,\n    v202411201531_create_bar,\n    v202411201532_create_baz,\n];\n"
        );
    }

    #[test]
    fn errors_on_duplicate_module() {
        // Given
        let content = "scylla_rs_migrate::define_migrations![v202411201530_create_users];\n";

        // When
        let err = update_explicit_mod_rs(content, "v202411201530_create_users").unwrap_err();

        // Then
        assert!(matches!(err, ModRsUpdateError::AlreadyPresent(_)));
    }

    #[test]
    fn errors_on_discovery_mode() {
        // Given
        let content = "scylla_rs_migrate::define_migrations!(\"src/migrations\");\n";

        // When
        let err = update_explicit_mod_rs(content, "v202411201530_create_users").unwrap_err();

        // Then
        assert!(matches!(err, ModRsUpdateError::DiscoveryMode));
    }

    #[test]
    fn errors_on_no_invocation() {
        // Given
        let content = "// no macro here\n";

        // When
        let err = update_explicit_mod_rs(content, "v202411201530_create_users").unwrap_err();

        // Then
        assert!(matches!(err, ModRsUpdateError::NoInvocation));
    }

    #[test]
    fn errors_on_multiple_invocations() {
        // Given
        let content = "scylla_rs_migrate::define_migrations![v202411201530_create_users];\nscylla_rs_migrate::define_migrations![v202411201531_add_email];\n";

        // When
        let err = update_explicit_mod_rs(content, "v202411201532_add_phone").unwrap_err();

        // Then
        assert!(matches!(err, ModRsUpdateError::MultipleInvocations(2)));
    }

    #[test]
    fn errors_on_malformed_arguments() {
        // Given
        let content = "scylla_rs_migrate::define_migrations![v202411201530_create_users v202411201531_add_email];\n";

        // When
        let err = update_explicit_mod_rs(content, "v202411201532_add_phone").unwrap_err();

        // Then
        assert!(matches!(err, ModRsUpdateError::ParseArguments(_)));
    }
}
