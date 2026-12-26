//! The pages' HTML around their content: the top bar, the sidebar, the
//! page's contents and the pager. Plain HTML that reads with scripts off;
//! `site.js` adds the theme switch, the search, the copy buttons, the
//! menu on narrow screens and the example players.

use std::fmt::Write as _;

use crate::html::{esc, relative, root};
use crate::{GITHUB, GITHUB_BLOB, SITE};

/// A sidebar section, its entries as (label, output page).
#[derive(Debug, Clone)]
pub struct NavSection {
    pub title: String,
    pub items: Vec<(String, String)>,
}

/// What a page is wrapped with.
#[derive(Debug)]
pub struct Page<'a> {
    pub title: &'a str,
    pub out: &'a str,
    pub body: &'a str,
    pub toc: &'a str,
    pub nav: &'a [NavSection],
    pub prev: Option<&'a (String, String)>,
    pub next: Option<&'a (String, String)>,
    /// The source on GitHub, for "Edit this page".
    pub source: Option<&'a str>,
}

/// The theme is chosen before the first paint, so a dark reader never
/// sees a light flash. A stored choice that cannot be read is no choice.
const THEME_BOOT: &str = "<script>try{var t=localStorage.getItem('strand-theme');\
if(t==='light'||t==='dark')document.documentElement.dataset.theme=t}catch(e){}</script>";

const MARK: &str = "<svg class=\"mark\" viewBox=\"0 0 32 32\" aria-hidden=\"true\">\
<path d=\"M4 22c6 0 6-12 12-12s6 12 12 12\"/><path d=\"M4 10c6 0 6 12 12 12s6-12 12-12\"/></svg>";

/// System, Light or Dark; `site.js` presses the one in use.
const THEME_SWITCH: &str = "<div class=\"seg theme\" role=\"group\" aria-label=\"Theme\">\
<button type=\"button\" data-theme=\"system\" title=\"Follow the system\" aria-label=\"System\" aria-pressed=\"true\">\
<svg viewBox=\"0 0 16 16\" aria-hidden=\"true\"><rect x=\"2\" y=\"3\" width=\"12\" height=\"8\" rx=\"1.5\"/><path d=\"M6 14h4\"/></svg></button>\
<button type=\"button\" data-theme=\"light\" title=\"Light\" aria-label=\"Light\" aria-pressed=\"false\">\
<svg viewBox=\"0 0 16 16\" aria-hidden=\"true\"><circle cx=\"8\" cy=\"8\" r=\"3\"/>\
<path d=\"M8 1.5v1.5M8 13v1.5M1.5 8H3M13 8h1.5M3.4 3.4l1 1M11.6 11.6l1 1M3.4 12.6l1-1M11.6 4.4l1-1\"/></svg></button>\
<button type=\"button\" data-theme=\"dark\" title=\"Dark\" aria-label=\"Dark\" aria-pressed=\"false\">\
<svg viewBox=\"0 0 16 16\" aria-hidden=\"true\"><path d=\"M13 9.5A5.5 5.5 0 0 1 6.5 3a5.5 5.5 0 1 0 6.5 6.5z\"/></svg></button></div>";

/// Cloudflare, which serves the site, replaces what looks like an email
/// address with "[email protected]", and a node's label in a figure
/// (`col@toasts.strand:15`) looks like one. The site has no address to
/// hide, so every page's body is marked to be left alone.
const EMAIL_OFF: &str = "<!--email_off-->\n";

fn head(o: &mut String, title: &str, out: &str, description: &str, markdown: bool) {
    let r = root(out);
    // The page as markdown, for a reader that wants it (llms.rs).
    let alternate = if markdown {
        format!(
            "<link rel=\"alternate\" type=\"text/markdown\" href=\"{}\">\n",
            crate::llms::md_path(out.rsplit('/').next().unwrap_or(out))
        )
    } else {
        String::new()
    };
    let _ = write!(
        o,
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover\">\n\
         <title>{title}</title>\n<meta name=\"description\" content=\"{description}\">\n\
         <meta property=\"og:type\" content=\"website\">\n<meta property=\"og:site_name\" content=\"Strand\">\n\
         <meta property=\"og:title\" content=\"{title}\">\n\
         <meta property=\"og:description\" content=\"{description}\">\n\
         <meta property=\"og:url\" content=\"{SITE}{out}\">\n\
         <meta property=\"og:image\" content=\"{SITE}assets/social.png\">\n\
         <meta name=\"twitter:card\" content=\"summary_large_image\">\n{THEME_BOOT}\n\
         <link rel=\"stylesheet\" href=\"{r}theme.css\">\n<link rel=\"stylesheet\" href=\"{r}assets/site.css\">\n\
         <link rel=\"icon\" href=\"{r}assets/mark.svg\" type=\"image/svg+xml\">\n\
         {alternate}<link rel=\"help\" type=\"text/markdown\" href=\"{r}llms.txt\" title=\"llms.txt\">\n\
         <script src=\"{r}{manifest}\" defer></script>\n\
         <script src=\"{r}assets/site.js\" defer></script>\n</head>\n",
        title = esc(title),
        description = esc(description),
        manifest = crate::example::MANIFEST,
    );
}

fn topbar(o: &mut String, out: &str, current: &str) {
    let r = root(out);
    let link = |o: &mut String, href: &str, label: &str, key: &str| {
        let cur = if key == current {
            " aria-current=\"page\""
        } else {
            ""
        };
        let _ = write!(o, "<a href=\"{href}\"{cur}>{label}</a>");
    };
    let _ = write!(
        o,
        "<header class=\"top\"><div class=\"top-in\">\
         <button type=\"button\" class=\"btn quiet icon menu\" aria-label=\"Menu\" aria-expanded=\"false\" aria-controls=\"sidebar\">\
         <svg viewBox=\"0 0 16 16\" aria-hidden=\"true\"><path d=\"M2.5 4.5h11M2.5 8h11M2.5 11.5h11\"/></svg></button>\
         <a class=\"brand\" href=\"{r}index.html\">{MARK}<span>strand</span></a><nav class=\"top-nav\" aria-label=\"Site\">"
    );
    link(o, &format!("{r}guide/index.html"), "Guide", "guide");
    link(
        o,
        &format!("{r}how-to/calendar-popup.html"),
        "How-to",
        "how-to",
    );
    link(
        o,
        &format!("{r}concepts/motion.html"),
        "Concepts",
        "concepts",
    );
    link(
        o,
        &format!("{r}reference/elements/index.html"),
        "Reference",
        "reference",
    );
    // The search field works only with the script, which shows it, as it
    // does the theme switch.
    let _ = writeln!(
        o,
        "</nav><div class=\"top-end\"><div class=\"search\" role=\"search\">\
         <svg class=\"search-icon\" viewBox=\"0 0 16 16\" aria-hidden=\"true\"><circle cx=\"7\" cy=\"7\" r=\"4.5\"/>\
         <path d=\"M10.5 10.5 14 14\"/></svg><input type=\"search\" class=\"search-input\" id=\"search\" \
         placeholder=\"Search the docs\" aria-label=\"Search the documentation\" autocomplete=\"off\" spellcheck=\"false\" \
         role=\"combobox\" aria-expanded=\"false\" aria-controls=\"search-results\" aria-autocomplete=\"list\">\
         <kbd class=\"search-key\" aria-hidden=\"true\">/</kbd>\
         <div class=\"search-results\" id=\"search-results\" role=\"listbox\" aria-label=\"Search results\" hidden></div></div>\
         <a class=\"btn quiet gh\" href=\"{GITHUB}\">GitHub</a>{THEME_SWITCH}</div></div></header>"
    );
}

/// The sidebar, the page `out` in it marked current.
fn sidebar(o: &mut String, nav: &[NavSection], out: &str) {
    o.push_str("<nav class=\"sidebar\" id=\"sidebar\" aria-label=\"Documentation\">");
    for s in nav {
        let _ = write!(o, "<p class=\"side-title\">{}</p><ul>", esc(&s.title));
        for (label, to) in &s.items {
            let cur = if to == out {
                " aria-current=\"page\""
            } else {
                ""
            };
            let _ = write!(
                o,
                "<li><a href=\"{}\"{cur}>{}</a></li>",
                relative(out, to),
                esc(label)
            );
        }
        o.push_str("</ul>");
    }
    o.push_str("</nav>");
}

fn section_of(out: &str) -> &str {
    out.split('/').next().unwrap_or("")
}

/// A documentation page.
pub fn doc(p: &Page) -> String {
    let mut o = String::new();
    head(
        &mut o,
        &format!("{} · Strand", p.title),
        p.out,
        &format!("{} — Strand, a toolkit for Wayland shells.", p.title),
        true,
    );
    o.push_str("<body class=\"doc\">\n");
    o.push_str(EMAIL_OFF);
    topbar(&mut o, p.out, section_of(p.out));
    o.push_str("<div class=\"layout\">");
    sidebar(&mut o, p.nav, p.out);
    o.push_str("<main class=\"main\" id=\"main\"><article class=\"prose\">");
    o.push_str(p.body);
    o.push_str("</article><footer class=\"pager\">");
    if let Some((label, out)) = p.prev {
        let _ = write!(
            o,
            "<a class=\"prev\" href=\"{}\"><span>Previous</span>{}</a>",
            relative(p.out, out),
            esc(label)
        );
    }
    if let Some((label, out)) = p.next {
        let _ = write!(
            o,
            "<a class=\"next\" href=\"{}\"><span>Next</span>{}</a>",
            relative(p.out, out),
            esc(label)
        );
    }
    o.push_str("</footer>");
    // The page as markdown, and the whole site's for language models
    // (llms.rs); under the page where the contents column is hidden.
    let md = crate::llms::md_path(p.out.rsplit('/').next().unwrap_or(p.out));
    let r = root(p.out);
    let llm = format!(
        "<a href=\"{md}\">This page as Markdown</a><a href=\"{r}{}\">llms.txt</a>",
        crate::llms::INDEX
    );
    o.push_str("<p class=\"edit\">");
    if let Some(src) = p.source {
        let _ = write!(o, "<a href=\"{GITHUB_BLOB}{src}\">This page on GitHub</a>");
    }
    let _ = write!(
        o,
        "{llm}</p></main><aside class=\"aside\"><div class=\"aside-in\">{}\
         <p class=\"page-md\">{llm}</p></div></aside></div>\n<!--/email_off-->\n</body>\n</html>\n",
        p.toc
    );
    o
}

/// The home page: the content wide, the sidebar only where the menu
/// opens it (narrow screens, where the top bar's links are hidden).
pub fn home(body: &str, out: &str, nav: &[NavSection]) -> String {
    let mut o = String::new();
    head(
        &mut o,
        "Strand",
        out,
        "Strand is a toolkit for Wayland shells: bars, launchers, lock screens and panels in one small typed language that animates, reloads live and stays idle.",
        false,
    );
    o.push_str("<body class=\"home\">\n");
    o.push_str(EMAIL_OFF);
    topbar(&mut o, out, "");
    sidebar(&mut o, nav, out);
    let _ = write!(
        o,
        "<main class=\"home-main\" id=\"main\">{body}</main>\n<footer class=\"foot\"><div class=\"foot-in\">\
         <span>{MARK}strand</span><span><a href=\"{GITHUB}\">Strand on GitHub</a>. \
         Every example on these pages is checked each time the site is built.</span></div></footer>\n<!--/email_off-->\n</body>\n</html>\n"
    );
    o
}
