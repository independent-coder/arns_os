//! **ArnsJS** — Pure-Rust `#![no_std]` ES2023+ JavaScript Engine for ArnsOS
//! powered by `quickrs-core` (`eugenehp/quickjs-rs`).
#![no_std]
extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use quickrs_core::prelude::*;

/// Convert a `quickrs_core::Value` to a UTF-8 Rust `String`.
pub fn value_to_rust_string(val: &Value) -> String {
    if let Some(js) = val.as_string() {
        return String::from_utf16_lossy(&js.to_utf16());
    }
    format!("{:?}", val)
}

/// Evaluate a JavaScript snippet with a fresh `quickrs_core::Context`
/// (captures `console.log(...)` output and returns the last expression as string).
pub fn eval_with_logs(code: &str) -> (Result<String, String>, Vec<String>) {
    let mut ctx = Context::new();
    let prelude = r#"
        var __arns_logs = [];
        var console = {
            log: function() {
                var out = "";
                for (var i = 0; i < arguments.length; i++) {
                    if (i > 0) out += " ";
                    out += String(arguments[i]);
                }
                __arns_logs.push(out);
            },
            warn: function() { console.log.apply(null, arguments); },
            error: function() { console.log.apply(null, arguments); }
        };
    "#;
    let _ = ctx.eval(prelude);

    let res = match ctx.eval(code) {
        Ok(val) => {
            if let Some(js) = val.as_string() {
                Ok(String::from_utf16_lossy(&js.to_utf16()))
            } else {
                // Coerce via JS `String(...)` by storing on global or formatting
                Ok(value_to_rust_string(&val))
            }
        }
        Err(err) => Err(value_to_rust_string(&err)),
    };

    let mut logs = Vec::new();
    if let Ok(joined) = ctx.eval("__arns_logs.join('\\n')") {
        let s = value_to_rust_string(&joined);
        if !s.is_empty() {
            for line in s.lines() {
                logs.push(line.to_string());
            }
        }
    }
    (res, logs)
}

/// Execute inline `<script>...</script>` blocks found in an HTML page inside a
/// sandboxed `quickrs-core` VM with a lightweight `document` / `window` / `console` shim.
/// Returns `(updated_html, console_logs, scripts_run)`.
pub fn run_page_scripts(html: &str) -> (String, Vec<String>, usize) {
    // Extract inline <script> blocks (skipping external src= and json/ld+json)
    let mut scripts: Vec<&str> = Vec::new();
    let bytes = html.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && scripts.len() < 16 {
        if bytes[i] == b'<' {
            if let Some(gt) = html[i + 1..].find('>') {
                let tag = html[i + 1..i + 1 + gt].trim();
                let low = tag.to_ascii_lowercase();
                if low.starts_with("script") && !low.starts_with("script/") {
                    let body_start = i + 1 + gt + 1;
                    if let Some(end_rel) = html[body_start..].to_ascii_lowercase().find("</script") {
                        let is_external = low.contains("src=");
                        let is_data = low.contains("application/json") || low.contains("application/ld+json");
                        if !is_external && !is_data {
                            let code = html[body_start..body_start + end_rel].trim();
                            if !code.is_empty() && code.len() <= 32768 {
                                scripts.push(code);
                            }
                        }
                        i = body_start + end_rel + 9;
                        continue;
                    }
                }
                i += gt + 2;
                continue;
            }
        }
        i += 1;
    }

    if scripts.is_empty() {
        return (html.to_string(), Vec::new(), 0);
    }

    let mut ctx = Context::new();
    let dom_shim = r##"
        var __arns_logs = [];
        var __arns_writes = [];
        var __arns_id_text = {};
        var console = {
            log: function() {
                var out = "";
                for (var i = 0; i < arguments.length; i++) {
                    if (i > 0) out += " ";
                    out += String(arguments[i]);
                }
                __arns_logs.push(out);
            },
            warn: function() { console.log.apply(null, arguments); },
            error: function() { console.log.apply(null, arguments); }
        };
        var window = globalThis;
        var navigator = { userAgent: "ArnsWeb/3.0 (ArnsOS x86_64; QuickJS-rs)" };
        var location = { href: "", protocol: "https:", host: "", pathname: "/" };
        var document = {
            title: "",
            cookie: "",
            write: function(s) { __arns_writes.push(String(s)); },
            writeln: function(s) { __arns_writes.push(String(s) + "\n"); },
            getElementById: function(id) {
                var key = String(id);
                return {
                    id: key,
                    style: {},
                    set textContent(v) { __arns_id_text[key] = String(v); },
                    set innerText(v) { __arns_id_text[key] = String(v); },
                    set innerHTML(v) { __arns_id_text[key] = String(v); },
                    get textContent() { return __arns_id_text[key] || ""; },
                    addEventListener: function() {},
                    classList: { add: function(){}, remove: function(){}, toggle: function(){} }
                };
            },
            querySelector: function(sel) {
                if (typeof sel === "string" && sel.charAt(0) === "#") {
                    return document.getElementById(sel.slice(1));
                }
                return document.getElementById("_anon");
            },
            querySelectorAll: function() { return []; },
            createElement: function() { return document.getElementById("_new"); },
            addEventListener: function() {}
        };
        function setTimeout(fn) { try { if (typeof fn === "function") fn(); } catch(e) {} return 1; }
        function clearTimeout() {}
        function setInterval() { return 1; }
        function clearInterval() {}
    "##;
    let _ = ctx.eval(dom_shim);

    let mut executed = 0usize;
    for sc in &scripts {
        let _ = ctx.eval(sc);
        executed += 1;
    }

    let mut out_html = html.to_string();

    // Apply `document.getElementById(id).textContent / innerHTML = ...` mutations into HTML!
    if let Ok(pairs_val) = ctx.eval(
        "Object.keys(__arns_id_text).map(function(k){ return k + '\\t' + __arns_id_text[k]; }).join('\\n')"
    ) {
        let pairs_s = value_to_rust_string(&pairs_val);
        for line in pairs_s.lines() {
            if let Some((id, new_txt)) = line.split_once('\t') {
                let pat1 = format!("id=\"{}\"", id);
                let pat2 = format!("id='{}'", id);
                if let Some(pos) = out_html.find(&pat1).or_else(|| out_html.find(&pat2)) {
                    if let Some(gt_rel) = out_html[pos..].find('>') {
                        let content_start = pos + gt_rel + 1;
                        if let Some(lt_rel) = out_html[content_start..].find('<') {
                            let content_end = content_start + lt_rel;
                            out_html.replace_range(content_start..content_end, new_txt);
                        }
                    }
                }
            }
        }
    }

    // Append any `document.write(...)` output before `</body>`
    if let Ok(wr_val) = ctx.eval("__arns_writes.join('')") {
        let wr = value_to_rust_string(&wr_val);
        if !wr.is_empty() {
            if let Some(pos) = out_html.to_ascii_lowercase().rfind("</body>") {
                out_html.insert_str(pos, &wr);
            } else {
                out_html.push_str(&wr);
            }
        }
    }

    let mut logs = Vec::new();
    if let Ok(joined) = ctx.eval("__arns_logs.join('\\n')") {
        let s = value_to_rust_string(&joined);
        if !s.is_empty() {
            for line in s.lines() {
                logs.push(line.to_string());
            }
        }
    }

    (out_html, logs, executed)
}
