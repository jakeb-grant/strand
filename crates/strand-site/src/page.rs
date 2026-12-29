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

/// The mark: one turn of a helix, the strand in front an S. `site/assets/mark.svg`
/// is the same two paths, with its own colours for a browser's tab.
const MARK: &str = "<svg class=\"mark\" viewBox=\"0 0 32 32\" aria-hidden=\"true\">\
<path class=\"back\" d=\"M9.52 14.51C9.06 14.5 7.51 15.3 7.08 15.59C4.84 17.09 3.81 19.76 4.48 22.38C4.76 23.48 5.31 24.47 5.96 25.39C6.36 25.94 7.02 26.84 7.6 27.18C8.19 27.52 8.91 27.59 9.56 27.38C9.77 27.31 9.96 27.22 10.14 27.1C10.6 26.8 10.94 26.35 11.11 25.83C11.7 24.03 10.16 23.21 9.42 21.79C9.28 21.52 9.15 21.21 9.13 20.9C9.02 19.45 10.96 19.07 12.04 18.88C12.2 18.85 12.72 18.78 12.84 18.72C12.99 18.64 13.09 18.46 13.07 18.28C13.07 18.2 13.04 18.13 12.99 18.06C12.85 17.85 12.03 17.09 11.79 16.84C11.35 16.38 10.92 15.91 10.5 15.43C10.35 15.26 9.95 14.73 9.82 14.62C9.74 14.55 9.64 14.51 9.52 14.51ZM23.2 4.5C23.05 4.5 22.9 4.51 22.75 4.54C22.12 4.66 21.56 5.02 21.19 5.56C20.95 5.9 20.81 6.31 20.77 6.73C20.69 7.78 21.14 8.23 21.74 8.97C22.05 9.36 22.37 9.8 22.6 10.25C22.73 10.51 22.85 10.81 22.87 11.1C22.98 12.55 21.04 12.93 19.96 13.12C19.79 13.15 19.28 13.22 19.16 13.28C19 13.37 18.91 13.54 18.93 13.72C18.94 13.82 18.97 13.9 19.04 13.98C19.22 14.21 19.74 14.69 19.98 14.93C20.64 15.61 21.29 16.3 21.89 17.03C22 17.16 22.14 17.38 22.28 17.45C22.57 17.59 23.44 17.19 23.74 17.06C26.67 15.76 28.32 12.83 27.53 9.66C27.24 8.48 26.63 7.42 25.92 6.45C25.2 5.47 24.53 4.5 23.2 4.5Z\"/>\
<path d=\"M16.32 2C15.94 2 15.38 2.12 14.99 2.21C13.27 2.57 11.62 3.19 10.38 4.48C9.54 5.36 8.98 6.46 8.75 7.64C8.11 11.04 10.42 13.77 12.62 16.05C13.62 17.08 14.67 18.07 15.68 19.1C16.51 19.95 18.34 21.84 18.49 23.01C18.54 23.4 18.43 23.79 18.18 24.1C17.87 24.47 17.3 24.69 16.85 24.83C16.17 25.04 15.14 25.13 14.59 25.41C13.9 25.75 13.42 26.4 13.29 27.15C13.16 27.9 13.38 28.67 13.91 29.23C14.36 29.72 15.01 30 15.68 30C16.06 30 16.62 29.88 17.01 29.79C18.73 29.43 20.38 28.81 21.62 27.52C22.46 26.64 23.02 25.54 23.25 24.36C23.89 20.96 21.58 18.23 19.38 15.95C18.38 14.92 17.33 13.93 16.32 12.9C15.49 12.05 13.66 10.16 13.51 8.99C13.46 8.6 13.57 8.21 13.82 7.9C14.13 7.53 14.7 7.31 15.15 7.17C15.83 6.96 16.86 6.87 17.41 6.59C18.1 6.25 18.58 5.6 18.71 4.85C18.84 4.1 18.62 3.33 18.09 2.77C17.64 2.28 16.99 2 16.32 2Z\"/></svg>";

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
         <link rel=\"apple-touch-icon\" href=\"{r}assets/touch-icon.png\">\n\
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

#[cfg(test)]
mod tests {
    /// The tab's icon is a file of its own, since it needs its own colours.
    /// It and the mark in the page are one drawing.
    #[test]
    fn the_tabs_icon_is_the_pages_mark() {
        let paths = |svg: &str| -> Vec<String> {
            svg.split(" d=\"")
                .skip(1)
                .map(|s| s.split('"').next().unwrap().to_string())
                .collect()
        };
        let icon = include_str!("../../../site/assets/mark.svg");
        assert_eq!(paths(super::MARK).len(), 2);
        assert_eq!(paths(super::MARK), paths(icon));
    }

    /// Every picture a page's head names is one the site has: its icons,
    /// and what a shared link shows.
    #[test]
    fn the_heads_pictures_exist() {
        let mut head = String::new();
        super::head(&mut head, "Title", "index.html", "Words", false);
        let site = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../site");
        let named: Vec<&str> = head
            .split('"')
            .filter(|w| w.ends_with(".png") || w.ends_with(".svg"))
            .filter_map(|w| w.find("assets/").map(|i| &w[i..]))
            .collect();
        assert_eq!(named.len(), 3, "{named:?}");
        for picture in named {
            assert!(site.join(picture).is_file(), "no {picture}");
        }
    }
}
