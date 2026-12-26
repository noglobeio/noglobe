// Calls and types for the languages with static types: Go, Rust, Java.
// Used by generate.mjs.
import { more } from "./more.mjs";

export const words = (s) => s.replace(/([a-z0-9])([A-Z])/g, "$1 $2").split(/[^A-Za-z0-9]+/).filter(Boolean).map((w) => w.toLowerCase());
const cap = (w) => w[0].toUpperCase() + w.slice(1);
export const pascal = (s) => words(s).map(cap).join("");
export const camel = (s) => words(s).map((w, i) => (i ? cap(w) : w)).join("");
export const snake = (s) => words(s).join("_");

/** Named types and calls, independent of a language. */
function model(api, calls) {
  const types = new Map();
  const isNull = (s) => s?.type === "null";
  // { kind, of, name, optional }
  const type = (s, name) => {
    if (!s) return { kind: "any" };
    if (s.$ref) return { kind: "named", name: s.$ref.split("/").pop() };
    if (s.oneOf) {
      const rest = s.oneOf.filter((x) => !isNull(x));
      return { ...(rest.length === 1 ? type(rest[0], name) : { kind: "any" }), optional: rest.length < s.oneOf.length };
    }
    if (Array.isArray(s.type)) {
      const rest = s.type.filter((t) => t !== "null");
      return { ...(rest.length === 1 ? type({ ...s, type: rest[0] }, name) : { kind: "any" }), optional: rest.length < s.type.length };
    }
    if (s.allOf || s.properties) return add(name, s);
    if (s.type === "array") return { kind: "list", of: type(s.items, name.replace(/ies$/, "y").replace(/s$/, "") || name) };
    if (s.type === "object") return s.additionalProperties ? { kind: "map", of: type(s.additionalProperties, `${name}Value`) } : { kind: "any" };
    return { kind: { integer: "int", number: "float", boolean: "bool", string: "string" }[s.type] ?? "any" };
  };
  const fields = (s, name) => {
    if (s.$ref) return fields(api.components.schemas[s.$ref.split("/").pop()], name);
    if (s.allOf) return s.allOf.flatMap((x) => fields(x, name));
    return Object.entries(s.properties ?? {}).map(([k, v]) => {
      const t = type(v, name + pascal(k));
      const note = [v.description, v.enum && `One of ${v.enum.join(", ")}`].filter(Boolean).join(". ");
      return { key: k, type: t, optional: t.optional || !s.required?.includes(k), note };
    });
  };
  const add = (name, s) => {
    if (types.has(name)) throw new Error(`two types ${name}`);
    types.set(name, null); // keeps the order
    types.set(name, { name, fields: fields(s, name) });
    return { kind: "named", name };
  };
  for (const [n, s] of Object.entries(api.components.schemas)) if (n !== "Error") add(n, s);
  const list = calls.map((c) => {
    const name = pascal(c.name);
    const args = c.args.map((a) => {
      const t = a.name === "overwrite" ? { kind: "bool" } : type(a.schema, `${name}${pascal(a.name)}`);
      return { key: a.name, type: t, optional: !a.required, query: a.in === "query", note: a.schema?.description ?? "" };
    });
    // Answers that the description leaves open come as JSON.
    const open = c.method === "GET" || c.result;
    const known = c.result && (c.result.$ref || c.result.properties || c.result.allOf);
    return { ...c, args, request: args.length ? `${name}Request` : null, response: c.receives ? null : known ? type(c.result, `${name}Result`) : open ? { kind: "any" } : null };
  });
  return { types: [...types.values()], calls: list };
}

// ------------------------------------------------------------------------- Go
function go({ types, calls }, head) {
  const up = (s) => words(s).map((w) => ({ id: "ID", uri: "URI", url: "URL", mfa: "MFA", etag: "ETag", sso: "SSO" })[w] ?? cap(w)).join("");
  const t = (x) => ({ int: "int64", float: "float64", bool: "bool", string: "string", any: "json.RawMessage", list: () => `[]${t(x.of)}`, map: () => `map[string]${t(x.of)}`, named: () => x.name })[x.kind];
  const show = (x) => { const r = t(x); return typeof r === "function" ? r() : r; };
  const T = (x) => (x.kind === "list" ? `[]${T(x.of)}` : x.kind === "map" ? `map[string]${T(x.of)}` : show(x));
  const field = (f, opt) => (opt && !["list", "map", "any"].includes(f.type.kind) ? `*${T(f.type)}` : T(f.type));
  const doc = (s) => (s ? `\t// ${s}\n` : "");
  const struct = (name, fs, note, req) => `// ${name} ${note}\ntype ${name} struct {\n${fs.map((f) => `${doc(f.note)}\t${up(f.key)} ${field(f, f.optional)} \`json:"${req && f.query ? "-" : `${f.key}${f.optional ? ",omitempty" : ""}`}"\``).join("\n")}\n}`;
  const fn = (c) => {
    const p = ["ctx context.Context", ...c.inPath.map((x) => `${camel(x)} string`)];
    if (c.request) p.push(`req ${c.request}`);
    if (c.sends) p.push("data io.Reader", "size int64");
    const out = c.receives ? "io.ReadCloser" : c.response ? `*${T(c.response)}` : null;
    const at = c.inPath.length ? `path("${c.path.replace(/\{\w+\}/g, "%s")}", ${c.inPath.map(camel).join(", ")})` : `"${c.path}"`;
    const query = c.args.filter((a) => a.query);
    const lines = [];
    if (query.length) lines.push("q := query{}", ...query.map((a) => (a.optional ? `if req.${up(a.key)} != nil {\n\t\tq.set("${a.key}", *req.${up(a.key)})\n\t}` : `q.set("${a.key}", req.${up(a.key)})`)));
    const call = [`"${c.method}"`, at, query.length ? "q" : "nil"];
    if (c.receives) lines.push(`return c.stream(ctx, ${call.join(", ")})`);
    else if (c.sends) lines.push(`out := new(${T(c.response)})`, `return out, c.upload(ctx, ${call.join(", ")}, data, size, out)`);
    else {
      const body = c.hasBody ? (c.request ? "req" : "struct{}{}") : "nil";
      if (out) lines.push(`out := new(${T(c.response)})`, `return out, c.Do(ctx, ${call.join(", ")}, ${body}, out)`);
      else lines.push(`return c.Do(ctx, ${call.join(", ")}, ${body}, nil)`);
    }
    return `// ${up(c.name)}: ${c.summary}.\nfunc (c *Client) ${up(c.name)}(${p.join(", ")}) ${out ? `(${out}, error)` : "error"} {\n\t${lines.join("\n\t")}\n}`;
  };
  const NOTE = "is part of an answer or a request of the API.";
  return `// Code generated from the API description of noglobe. DO NOT EDIT.

package noglobe

import (
	"context"
	"encoding/json"
	"io"
)

var _ json.RawMessage

${types.map((x) => struct(x.name, x.fields, NOTE)).join("\n\n")}

${calls.filter((c) => c.request).map((c) => struct(c.request, c.args, `holds the arguments of [Client.${up(c.name)}].`, true)).join("\n\n")}

${calls.map(fn).join("\n\n")}
`;
}

// ----------------------------------------------------------------------- Rust
function rust({ types, calls }, head) {
  const name = (s) => (["type", "match", "ref", "move", "use"].includes(snake(s)) ? `r#${snake(s)}` : snake(s));
  const T = (x) => (x.kind === "list" ? `Vec<${T(x.of)}>` : x.kind === "map" ? `BTreeMap<String, ${T(x.of)}>` : x.kind === "named" ? x.name : { int: "i64", float: "f64", bool: "bool", string: "String", any: "serde_json::Value" }[x.kind]);
  const field = (f, req) => {
    const attrs = [];
    if (req && f.query) attrs.push("skip");
    else if (f.optional) attrs.push("default", 'skip_serializing_if = "Option::is_none"');
    const doc = f.note ? `    /// ${f.note.replace(/[[\]<>]/g, "\\$&")}\n` : "";
    return `${doc}${attrs.length ? `    #[serde(${attrs.join(", ")})]\n` : ""}    pub ${name(f.key)}: ${f.optional ? `Option<${T(f.type)}>` : T(f.type)},`;
  };
  const struct = (n, fs, doc, req) => `/// ${doc}\n#[derive(Debug, Clone, Default, ${req ? "Serialize" : "Serialize, Deserialize"})]\npub struct ${n} {\n${fs.map((f) => field(f, req)).join("\n")}\n}`;
  const fn = (c) => {
    const p = ["&self", ...c.inPath.map((x) => `${name(x)}: &str`)];
    if (c.request) p.push(`req: &${c.request}`);
    if (c.sends) p.push("data: impl Into<reqwest::Body>");
    const out = c.receives ? "reqwest::Response" : c.response ? T(c.response) : "()";
    const query = c.args.filter((a) => a.query);
    const q = query.length ? `&[${query.map((a) => `("${a.key}", ${a.optional ? `req.${name(a.key)}.as_ref().map(ToString::to_string)` : `Some(req.${name(a.key)}.to_string())`})`).join(", ")}]` : "&[]";
    const at = c.inPath.length ? `&path("${c.path}", &[${c.inPath.map(name).join(", ")}])` : `"${c.path}"`;
    const m = `Method::${c.method}`;
    let body;
    if (c.receives) body = `self.stream(${m}, ${at}, ${q}).await`;
    else if (c.sends) body = `self.upload(${m}, ${at}, ${q}, data.into()).await`;
    else body = `self.${c.response ? "call" : "call_empty"}(${m}, ${at}, ${q}, ${c.hasBody ? (c.request ? "Some(req)" : "Some(&serde_json::json!({}))") : "None::<&()>"}).await`;
    return `    /// ${c.summary}.\n    pub async fn ${name(c.name)}(${p.join(", ")}) -> Result<${out}, Error> {\n        ${body}\n    }`;
  };
  return `// ${head}
//! Types and calls of the API.

use std::collections::BTreeMap;

use reqwest::Method;
use serde::{Deserialize, Serialize};

use crate::{Client, Error, path};

${types.map((x) => struct(x.name, x.fields, "Part of an answer or a request.")).join("\n\n")}

${calls.filter((c) => c.request).map((c) => struct(c.request, c.args, `Arguments of [\`Client::${snake(c.name)}\`].`, true)).join("\n\n")}

impl Client {
${calls.map(fn).join("\n\n")}
}
`;
}

// ----------------------------------------------------------------------- Java
function java({ types, calls }, head) {
  const RESERVED = ["this", "default", "public", "class", "new", "package", "import", "enum", "switch", "case"];
  const name = (s) => (RESERVED.includes(camel(s)) ? `${camel(s)}Value` : camel(s));
  const T = (x) => (x.kind === "list" ? `List<${T(x.of)}>` : x.kind === "map" ? `Map<String, ${T(x.of)}>` : x.kind === "named" ? x.name : { int: "Long", float: "Double", bool: "Boolean", string: "String", any: "JsonNode" }[x.kind]);
  const prim = (f) => (!f.optional && { int: "long", float: "double", bool: "boolean" }[f.type.kind]) || T(f.type);
  const DIR = "java/src/main/java/io/noglobe/client";
  const top = (more = "") => `// ${head}\npackage io.noglobe.client;\n\nimport com.fasterxml.jackson.annotation.JsonIgnoreProperties;\nimport com.fasterxml.jackson.annotation.JsonInclude;\nimport com.fasterxml.jackson.annotation.JsonProperty;\nimport com.fasterxml.jackson.databind.JsonNode;\nimport java.util.List;\nimport java.util.Map;\n${more}\n`;
  const esc = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;");
  const record = (x) => [`${DIR}/${x.name}.java`, `${top()}/**
 * Part of an answer or a request. What the server may leave out is {@code null}.
${x.fields.map((f) => ` *\n * @param ${name(f.key)} ${esc(f.note || words(f.key).join(" "))}`).join("\n")}
 */
@JsonIgnoreProperties(ignoreUnknown = true)
@JsonInclude(JsonInclude.Include.NON_NULL)
public record ${x.name}(
${x.fields.map((f) => `    @JsonProperty("${f.key}") ${prim(f)} ${name(f.key)}`).join(",\n")}) {}
`];
  const request = (c) => {
    const must = c.args.filter((a) => !a.optional), may = c.args.filter((a) => a.optional);
    return [`${DIR}/${c.request}.java`, `${top()}/** Arguments of {@link Noglobe#${name(c.name)}}. */
@JsonInclude(JsonInclude.Include.NON_NULL)
public final class ${c.request} {
${c.args.map((a) => `${a.query ? "" : `  @JsonProperty("${a.key}")\n`}  ${a.optional ? "" : "final "}${a.query ? "transient " : ""}${T(a.type)} ${name(a.key)};`).join("\n")}

  public ${c.request}(${must.map((a) => `${T(a.type)} ${name(a.key)}`).join(", ")}) {
${must.map((a) => `    this.${name(a.key)} = java.util.Objects.requireNonNull(${name(a.key)}, "${name(a.key)}");`).join("\n")}
  }
${may.map((a) => `\n  /** ${esc(a.note || `Optional: ${words(a.key).join(" ")}`)}. */\n  public ${c.request} ${name(a.key)}(${T(a.type)} value) {\n    this.${name(a.key)} = value;\n    return this;\n  }`).join("\n")}
}
`.replace(/\{\n\n  \}/g, "{}")];
  };
  const fn = (c) => {
    const p = c.inPath.map((x) => `String ${name(x)}`);
    if (c.request) p.push(`${c.request} request`);
    if (c.sends) p.push("HttpRequest.BodyPublisher data");
    const out = c.receives ? "InputStream" : c.response ? T(c.response) : "void";
    const query = c.args.filter((a) => a.query);
    const at = c.inPath.length ? `path("${c.path}", ${c.inPath.map(name).join(", ")})` : `"${c.path}"`;
    const q = query.length ? `query(${query.map((a) => `"${a.key}", request.${name(a.key)}`).join(", ")})` : `""`;
    let body;
    if (c.receives) body = `return stream("${c.method}", ${at} + ${q});`;
    else if (c.sends) body = `return upload("${c.method}", ${at} + ${q}, data, ${T(c.response)}.class);`;
    else body = `${c.response ? "return " : ""}call("${c.method}", ${at} + ${q}, ${c.hasBody ? (c.request ? "request" : "Map.of()") : "null"}, ${c.response ? `${T(c.response)}.class` : "Void.class"});`;
    return `  /** ${esc(c.summary)}. */\n  public ${out} ${name(c.name)}(${p.join(", ")}) throws IOException, InterruptedException {\n    ${body}\n  }`.replace(` + ""`, "");
  };
  // Only the imports that a file needs.
  const tidy = ([at, text]) => [at, text.replace(/^import .*\.(\w+);\n/gm, (line, n) => (text.split(new RegExp(`\\b${n}\\b`)).length > 2 ? line : "")).replace(/\n{3,}/g, "\n\n")];
  return [
    ...types.map(record), ...calls.filter((c) => c.request).map(request),
    [`${DIR}/Calls.java`, `// ${head}
package io.noglobe.client;

import com.fasterxml.jackson.databind.JsonNode;
import java.io.IOException;
import java.io.InputStream;
import java.net.http.HttpRequest;
import java.util.Map;

/** The calls of the API; see {@link Noglobe}. */
abstract class Calls {
  abstract <T> T call(String method, String path, Object body, Class<T> type) throws IOException, InterruptedException;

  abstract <T> T upload(String method, String path, HttpRequest.BodyPublisher data, Class<T> type)
      throws IOException, InterruptedException;

  abstract InputStream stream(String method, String path) throws IOException, InterruptedException;

  abstract String path(String template, String... values);

  abstract String query(Object... pairs);

${calls.map(fn).join("\n\n")}
}
`],
  ].map(tidy);
}

export function typed(api, calls, head) {
  const m = model(api, calls);
  return [["go/calls.go", go(m, head)], ["rust/src/calls.rs", rust(m, head)], ...java(m, head), ...more(m, head)];
}
