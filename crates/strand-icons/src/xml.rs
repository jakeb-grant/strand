//! (doc-formats, review) What an XML document is held to before
//! roxmltree reads it: a linear scan the services' XML reader and the
//! renderer's SVGs both start with, so neither can be ended or stalled by
//! a file somebody else wrote.
//!
//! roxmltree recurses once per nesting level (a few thousand levels
//! overflow a thread's stack, which aborts the process) and checks
//! duplicate attributes in quadratic time, copies the namespaces in
//! scope into each element that declares one and looks every entity
//! reference up in a list, so [`scan`] refuses, before roxmltree sees
//! it, a document nested deeper than [`MAX_DEPTH`], an element with more
//! than [`MAX_ATTRIBUTES`] attributes, more than [`MAX_NAMESPACES`]
//! namespaces in scope or [`MAX_NAMESPACE_COPIES`] copied in all, and a
//! DTD that declares more than [`MAX_ENTITIES`] entities, a parameter
//! entity, an external entity, an entity whose value holds `&`, `%` or
//! `<`, or entities whose references expand past the caller's budget.
//! The scan skips comments, CDATA, processing instructions and quoted
//! values, reads a DTD's internal subset token for token as roxmltree
//! does (so it skips nothing roxmltree reads), and refuses the document
//! at a construct it cannot follow, which roxmltree would refuse too; it
//! reads each byte a bounded number of times.

use std::collections::HashMap;

/// The deepest an XML document may nest (serde_json's own limit; real
/// inputs reach 12).
pub const MAX_DEPTH: usize = 128;

/// The most attributes one element may have (real ones have about 8).
pub const MAX_ATTRIBUTES: usize = 64;

/// The most namespace declarations in scope at one element (real
/// documents have about 10; an OpenDocument root about 35).
pub const MAX_NAMESPACES: usize = 64;

/// The most namespaces roxmltree copies in all: each element that
/// declares one copies those in scope (an Atom feed with XHTML entries
/// copies about a thousand).
pub const MAX_NAMESPACE_COPIES: usize = 1 << 20;

/// The most entities a DTD may declare, repeats included (real internal
/// subsets declare a handful).
pub const MAX_ENTITIES: usize = 256;

/// Where a construct ends: the index after `end`, searched from `from`.
fn after(b: &[u8], from: usize, end: &[u8]) -> Option<usize> {
    let rest = b.get(from..)?;
    rest.windows(end.len())
        .position(|w| w == end)
        .map(|i| from + i + end.len())
}

/// A quoted value starting at `i` (a quote): the index after its closing
/// quote.
fn quoted(b: &[u8], i: usize) -> Option<usize> {
    let q = *b.get(i)?;
    let close = b.get(i + 1..)?.iter().position(|c| *c == q)?;
    Some(i + 1 + close + 1)
}

fn starts(b: &[u8], i: usize, s: &[u8]) -> bool {
    b.get(i..).is_some_and(|r| r.starts_with(s))
}

/// The declared entities and how far their references have expanded.
struct Entities<'a> {
    declared: HashMap<&'a [u8], usize>,
    /// Declarations read, repeats included.
    count: usize,
    expanded: usize,
    budget: usize,
}

/// The open elements: how many namespaces each declares, how many are
/// in scope, and how many roxmltree will have copied.
#[derive(Default)]
struct Open {
    declared: Vec<usize>,
    in_scope: usize,
    copied: usize,
}

impl<'a> Entities<'a> {
    /// A reference may start at `i` (an `&`): its expansion counted.
    /// Returns where scanning goes on.
    fn reference(&mut self, b: &'a [u8], i: usize) -> Result<usize, String> {
        let name_end = b[i + 1..]
            .iter()
            .position(|c| !is_name_byte(*c))
            .map_or(b.len(), |p| i + 1 + p);
        if b.get(name_end) == Some(&b';')
            && let Some(len) = self.declared.get(&b[i + 1..name_end])
        {
            self.expanded = self.expanded.saturating_add(*len);
            if self.expanded > self.budget {
                return Err(format!(
                    "its declared entities expand past {} bytes",
                    self.budget
                ));
            }
        }
        Ok(name_end.max(i + 1))
    }
}

fn is_name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':') || c >= 0x80
}

/// See the module docs. `Ok`: roxmltree may be given it (which may still
/// refuse it). `budget` bounds what declared entities may expand to.
pub fn scan(b: &[u8], budget: usize) -> Result<(), String> {
    let mut entities = Entities {
        declared: HashMap::new(),
        count: 0,
        expanded: 0,
        budget,
    };
    let mut open = Open::default();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'&' => i = entities.reference(b, i)?,
            b'<' => {
                let next = if starts(b, i, b"<!--") {
                    after(b, i + 4, b"-->")
                } else if starts(b, i, b"<![CDATA[") {
                    after(b, i + 9, b"]]>")
                } else if starts(b, i, b"<?") {
                    after(b, i + 2, b"?>")
                } else if starts(b, i, b"<!DOCTYPE") {
                    doctype(b, i + 9, &mut entities)?
                } else if starts(b, i, b"</") {
                    if let Some(n) = open.declared.pop() {
                        open.in_scope -= n;
                    }
                    after(b, i + 2, b">")
                } else if starts(b, i, b"<!") {
                    after(b, i + 2, b">")
                } else {
                    tag(b, i + 1, &mut open, &mut entities)?
                };
                match next {
                    Some(n) => i = n,
                    // Not terminated, or a DTD roxmltree refuses: no
                    // XML. Refused here rather than trusting roxmltree
                    // to stop at the same place.
                    None => return Err(format!("it is not well-formed XML at byte {i}")),
                }
            }
            _ => i += 1,
        }
    }
    Ok(())
}

/// An opening tag whose name starts at `i`: its attributes and namespace
/// declarations counted, its values' references expanded, opened unless
/// it closes itself. The index after its `>`.
fn tag<'a>(
    b: &'a [u8],
    mut i: usize,
    open: &mut Open,
    entities: &mut Entities<'a>,
) -> Result<Option<usize>, String> {
    let mut attributes = 0usize;
    let mut namespaces = 0usize;
    // The last name read: an attribute's when `=` follows it.
    let mut name = (i, i);
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => {
                let Some(end) = quoted(b, i) else {
                    return Ok(None);
                };
                let mut j = i + 1;
                while j < end - 1 {
                    j = if b[j] == b'&' {
                        entities.reference(b, j)?.min(end - 1)
                    } else {
                        j + 1
                    };
                }
                i = end;
            }
            b'=' => {
                attributes += 1;
                if attributes > MAX_ATTRIBUTES {
                    return Err(format!(
                        "an element has more than {MAX_ATTRIBUTES} attributes"
                    ));
                }
                let n = &b[name.0..name.1];
                if n == b"xmlns" || n.starts_with(b"xmlns:") {
                    namespaces += 1;
                }
                i += 1;
            }
            b'>' => {
                if namespaces > 0 {
                    let in_scope = open.in_scope + namespaces;
                    if in_scope > MAX_NAMESPACES {
                        return Err(format!(
                            "it has more than {MAX_NAMESPACES} namespaces in scope"
                        ));
                    }
                    open.copied += in_scope;
                    if open.copied > MAX_NAMESPACE_COPIES {
                        return Err("its elements declare too many namespaces".into());
                    }
                }
                if b[i - 1] != b'/' {
                    open.declared.push(namespaces);
                    open.in_scope += namespaces;
                    if open.declared.len() > MAX_DEPTH {
                        return Err(format!("it nests deeper than {MAX_DEPTH} elements"));
                    }
                }
                return Ok(Some(i + 1));
            }
            c => {
                if is_name_byte(c) {
                    if !is_name_byte(b[i - 1]) {
                        name.0 = i;
                    }
                    name.1 = i + 1;
                }
                i += 1;
            }
        }
    }
    Ok(None)
}

/// XML's white space, as roxmltree skips it (`\x0c` is not).
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

fn skip_space(b: &[u8], mut i: usize) -> usize {
    while b.get(i).copied().is_some_and(is_space) {
        i += 1;
    }
    i
}

/// A DOCTYPE whose body starts at `i`, read as roxmltree reads it (its
/// name and external ID, then `[` or `>`), its internal subset's entity
/// declarations noted (and refused as the module docs say). The index
/// after its `>`; `None`: roxmltree refuses it too.
fn doctype<'a>(
    b: &'a [u8],
    mut i: usize,
    entities: &mut Entities<'a>,
) -> Result<Option<usize>, String> {
    while i < b.len() {
        match b[i] {
            b'"' | b'\'' => match quoted(b, i) {
                Some(n) => i = n,
                None => return Ok(None),
            },
            b'[' => return subset(b, i + 1, entities),
            b'>' => return Ok(Some(i + 1)),
            _ => i += 1,
        }
    }
    Ok(None)
}

/// An internal subset starting at `i`, tokenised exactly as roxmltree's
/// `parse_doctype` does: so a declaration the scan skips is one
/// roxmltree skips, and anything it does not know ends the scan where
/// roxmltree refuses the document. `<!ELEMENT`, `<!ATTLIST` and
/// `<!NOTATION` end at the first `>`, quotes or not (roxmltree's
/// `consume_decl`). The index after the subset's `]>`.
fn subset<'a>(
    b: &'a [u8],
    mut i: usize,
    entities: &mut Entities<'a>,
) -> Result<Option<usize>, String> {
    loop {
        i = skip_space(b, i);
        let next = if starts(b, i, b"<!ENTITY") {
            entity(b, i + 8, entities)?
        } else if starts(b, i, b"<!--") {
            after(b, i + 4, b"-->")
        } else if starts(b, i, b"<?") {
            after(b, i + 2, b"?>")
        } else if starts(b, i, b"]") {
            let end = skip_space(b, i + 1);
            return Ok((b.get(end) == Some(&b'>')).then_some(end + 1));
        } else if starts(b, i, b"<!ELEMENT")
            || starts(b, i, b"<!ATTLIST")
            || starts(b, i, b"<!NOTATION")
        {
            after(b, i + 2, b">")
        } else if b.get(i) == Some(&b'%') {
            return Err("its DTD uses a parameter entity".into());
        } else {
            None
        };
        match next {
            Some(n) => i = n,
            None => return Ok(None),
        }
    }
}

/// `<!ENTITY name "value">` from after `<!ENTITY`, read as roxmltree
/// reads it: an internal entity whose value is plain text is declared;
/// anything else is refused.
fn entity<'a>(
    b: &'a [u8],
    mut i: usize,
    entities: &mut Entities<'a>,
) -> Result<Option<usize>, String> {
    i = skip_space(b, i);
    if b.get(i) == Some(&b'%') {
        return Err("its DTD declares a parameter entity".into());
    }
    let start = i;
    while b.get(i).is_some_and(|c| is_name_byte(*c)) {
        i += 1;
    }
    let name = &b[start..i];
    i = skip_space(b, i);
    match b.get(i) {
        Some(b'"' | b'\'') => {
            let Some(end) = quoted(b, i) else {
                return Ok(None);
            };
            let value = &b[i + 1..end - 1];
            if value.iter().any(|c| matches!(c, b'&' | b'%' | b'<')) {
                return Err(format!(
                    "its DTD declares an entity `{}` holding `&`, `%` or `<`",
                    String::from_utf8_lossy(name)
                ));
            }
            // roxmltree looks each reference up in a list of every
            // declaration, repeats included.
            entities.count += 1;
            if entities.count > MAX_ENTITIES {
                return Err(format!(
                    "its DTD declares more than {MAX_ENTITIES} entities"
                ));
            }
            // roxmltree expands the first declaration of a name (as XML
            // says); the larger is counted, whichever that is.
            let len = entities.declared.entry(name).or_insert(0);
            *len = (*len).max(value.len());
            let close = skip_space(b, end);
            Ok((b.get(close) == Some(&b'>')).then_some(close + 1))
        }
        None => Ok(None),
        Some(_) => Err(format!(
            "its DTD declares an external entity `{}`",
            String::from_utf8_lossy(name)
        )),
    }
}
