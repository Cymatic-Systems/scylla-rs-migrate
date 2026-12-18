//! Normalization of migration sources for [`compute_checksum`][crate::compute_checksum]:
//! formatting, comments and doc comments must not change the checksum, code must.

use proc_macro2::{Delimiter, Group, Spacing, TokenStream, TokenTree};

/// Returns the canonical text of `source` that the checksum is computed over, or `source`
/// unchanged if it cannot be tokenised.
pub(crate) fn normalize(source: &str) -> String {
    source.parse::<TokenStream>().map_or_else(
        |_| source.to_owned(),
        |tokens| {
            let mut canonical = String::with_capacity(source.len());
            write_canonical(strip_doc_attributes(tokens), &mut canonical);
            canonical
        },
    )
}

/// Removes `#[doc = ...]` and `#![doc = ...]` attributes, which is what doc comments
/// (`///`, `//!`, `/** */`, `/*! */`) become in a token stream.
fn strip_doc_attributes(tokens: TokenStream) -> TokenStream {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        if let TokenTree::Punct(hash) = &tokens[i] {
            if hash.as_char() == '#' {
                let inner = matches!(tokens.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '!');
                let group_index = if inner { i + 2 } else { i + 1 };
                if let Some(TokenTree::Group(group)) = tokens.get(group_index) {
                    if is_doc_attribute(group) {
                        i = group_index + 1;
                        continue;
                    }
                }
            }
        }
        out.push(match &tokens[i] {
            TokenTree::Group(group) => {
                TokenTree::Group(Group::new(group.delimiter(), strip_doc_attributes(group.stream())))
            }
            other => other.clone(),
        });
        i += 1;
    }
    out.into_iter().collect()
}

/// Two-character prefixes of Rust's multi-character operators (`::`, `->`, `<<=`, `..=`, ...).
const OPERATOR_PAIRS: [&str; 21] = [
    "::", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "+=", "-=", "*=", "/=", "%=", "^=", "&=", "|=", "<<", ">>",
    "..", ".=",
];

/// Writes `tokens` in a canonical form that depends only on the token sequence: tokens are
/// separated by single spaces, except the characters of a multi-character operator and a
/// lifetime's quote, which are written together.
///
/// The form is defined here rather than taken from `TokenStream`'s `Display`, so stored
/// checksums do not depend on how a `proc-macro2` version formats tokens, and source
/// spacing such as `a:&b` versus `a: &b` does not matter.
fn write_canonical(tokens: TokenStream, out: &mut String) {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    for (i, token) in tokens.iter().enumerate() {
        match token {
            TokenTree::Group(group) => {
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::Brace => ("{", "}"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::None => ("", ""),
                };
                out.push_str(open);
                out.push(' ');
                write_canonical(group.stream(), out);
                out.push_str(close);
            }
            TokenTree::Ident(ident) => out.push_str(&ident.to_string()),
            TokenTree::Literal(literal) => out.push_str(&literal.to_string()),
            TokenTree::Punct(punct) => {
                out.push(punct.as_char());
                let glued = punct.spacing() == Spacing::Joint
                    && match tokens.get(i + 1) {
                        Some(TokenTree::Punct(next)) => {
                            OPERATOR_PAIRS.contains(&[punct.as_char(), next.as_char()].iter().collect::<String>().as_str())
                        }
                        Some(TokenTree::Ident(_)) => punct.as_char() == '\'',
                        _ => false,
                    };
                if glued {
                    continue;
                }
            }
        }
        out.push(' ');
    }
}

fn is_doc_attribute(group: &Group) -> bool {
    group.delimiter() == Delimiter::Bracket
        && matches!(group.stream().into_iter().next(), Some(TokenTree::Ident(ident)) if ident == "doc")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_form_is_independent_of_spacing() {
        // Given
        let compact: TokenStream = "fn f<'a>(x:&'a [u8])->Vec<u8>{x.to_vec()}".parse().expect("valid tokens");
        let spaced: TokenStream = "fn f < 'a > ( x : & 'a [ u8 ] ) -> Vec < u8 > { x . to_vec ( ) }".parse().expect("valid tokens");

        // When
        let (mut a, mut b) = (String::new(), String::new());
        write_canonical(compact, &mut a);
        write_canonical(spaced, &mut b);

        // Then
        assert_eq!(a, b);
        assert_eq!(a, "fn f < 'a > ( x : & 'a [ u8 ] ) -> Vec < u8 > { x . to_vec ( ) } ");
    }
}
