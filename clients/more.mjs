// Calls and types for C#, Swift, PHP and Ruby. In these languages arguments
// have names, so a call takes them directly and not in an object.
// Used by generate.mjs.
import { camel, pascal, snake, words } from "./typed.mjs";

const query = (c) => c.args.filter((a) => a.query);
const body = (c) => c.args.filter((a) => !a.query);
const lines = (s, before) => s.split("\n").map((l) => before + l).join("\n");

// ------------------------------------------------------------------------- C#
function csharp({ types, calls }, head) {
  const RESERVED = ["public", "default", "object", "event", "class", "new", "params", "ref", "in", "out"];
  const arg = (s) => (RESERVED.includes(camel(s)) ? `@${camel(s)}` : camel(s));
  const T = (x) => (x.kind === "list" ? `IReadOnlyList<${T(x.of)}>` : x.kind === "map" ? `IReadOnlyDictionary<string, ${T(x.of)}>` : x.kind === "named" ? x.name : { int: "long", float: "double", bool: "bool", string: "string", any: "JsonElement" }[x.kind]);
  const esc = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;");
  const type = (x) => `/// <summary>Part of an answer or a request. What the server may leave out is null.</summary>
public sealed record ${x.name}
{
${x.fields.map((f) => {
  const name = pascal(f.key) === x.name ? `${pascal(f.key)}Value` : pascal(f.key);
  return `    /// <summary>${esc(f.note || cap(words(f.key).join(" ")))}.</summary>
    [JsonPropertyName("${f.key}")]
    public ${f.optional ? "" : "required "}${T(f.type)}${f.optional ? "?" : ""} ${name} { get; init; }`.replace("..</", ".</");
}).join("\n\n")}${x.fields.some((f) => ["secret_key", "client_secret"].includes(f.key)) ? `

    /// <summary>The first field only: a secret must not get into a log.</summary>
    public override string ToString() => $"${x.name} {{ ${pascal(x.fields[0].key)} = {${pascal(x.fields[0].key)}} }}";` : ""}
}`;
  const fn = (c) => {
    const must = c.args.filter((a) => !a.optional), may = c.args.filter((a) => a.optional);
    const p = [...c.inPath.map((x) => `string ${arg(x)}`), ...must.map((a) => `${T(a.type)}${a.type.optional ? "?" : ""} ${arg(a.key)}`), ...may.map((a) => `${T(a.type)}? ${arg(a.key)} = null`), "CancellationToken cancel = default"];
    const out = c.response ? T(c.response) : null;
    const at = c.inPath.length ? `Path("${c.path}", ${c.inPath.map(arg).join(", ")})` : `"${c.path}"`;
    const q = query(c).length ? ` + Query(${query(c).map((a) => `("${a.key}", ${arg(a.key)})`).join(", ")})` : "";
    const b = c.hasBody ? `Body(${body(c).map((a) => `("${a.key}", ${arg(a.key)})`).join(", ")})` : "null";
    const run = `CallAsync${out ? `<${out}>` : ""}("${c.method}", ${at}${q}, ${b}, cancel)`;
    return `    /// <summary>${esc(c.summary)}.</summary>
    public Task${out ? `<${out}>` : ""} ${pascal(c.name)}Async(${p.join(", ")}) =>
        ${run};`;
  };
  return `// ${head}
#nullable enable
using System.Text.Json;
using System.Text.Json.Serialization;

namespace Noglobe;

${types.map(type).join("\n\n")}

public sealed partial class NoglobeAdmin
{
${calls.map(fn).join("\n\n")}
}
`;
}
const cap = (s) => s[0].toUpperCase() + s.slice(1);

// ---------------------------------------------------------------------- Swift
function swift({ types, calls }, head) {
  const RESERVED = ["public", "default", "class", "extension", "in", "where", "protocol", "operator"];
  const name = (s) => (RESERVED.includes(camel(s)) ? `\`${camel(s)}\`` : camel(s));
  const T = (x) => (x.kind === "list" ? `[${T(x.of)}]` : x.kind === "map" ? `[String: ${T(x.of)}]` : x.kind === "named" ? x.name : { int: "Int", float: "Double", bool: "Bool", string: "String", any: "JSONValue" }[x.kind]);
  const O = (f) => `${T(f.type)}${f.optional ? "?" : ""}`;
  const type = (x) => `/// Part of an answer or a request. What the server may leave out is nil.
public struct ${x.name}: Codable, Sendable, Equatable {
${x.fields.map((f) => `${f.note ? `    /// ${f.note}\n` : ""}    public var ${name(f.key)}: ${O(f)}`).join("\n")}

    public init(${x.fields.map((f) => `${name(f.key)}: ${O(f)}${f.optional ? " = nil" : ""}`).join(", ")}) {
${x.fields.map((f) => `        self.${name(f.key)} = ${name(f.key)}`).join("\n")}
    }

    enum CodingKeys: String, CodingKey {
${x.fields.map((f) => `        case ${name(f.key)} = "${f.key}"`).join("\n")}
    }
}`;
  const fn = (c) => {
    const must = c.args.filter((a) => !a.optional), may = c.args.filter((a) => a.optional);
    // Names in the path come without a label, like in the other libraries.
    const p = [...c.inPath.map((x) => `_ ${name(x)}: String`), ...must.map((a) => `${name(a.key)}: ${T(a.type)}${a.type.optional ? "?" : ""}`), ...may.map((a) => `${name(a.key)}: ${T(a.type)}? = nil`)];
    const out = c.response ? T(c.response) : null;
    const at = c.inPath.length ? `Self.path("${c.path}", ${c.inPath.map(name).join(", ")})` : `"${c.path}"`;
    const q = query(c).length ? `[${query(c).map((a) => `("${a.key}", ${a.optional ? `${name(a.key)}.map { "\\($0)" }` : `"\\(${name(a.key)})"`})`).join(", ")}]` : "[]";
    const b = c.hasBody ? (body(c).length ? `[${body(c).map((a) => `"${a.key}": ${name(a.key)}`).join(", ")}]` : "[:]") : "nil";
    const run = `call${out ? "" : "Empty"}("${c.method}", ${at}, ${q}, ${b})`;
    return `    /// ${c.summary}.
    ${out ? "@discardableResult\n    " : ""}public func ${name(c.name)}(${p.join(", ")}) async throws${out ? ` -> ${out}` : ""} {
        try await ${run}
    }`;
  };
  return `// ${head}
import Foundation

${types.map(type).join("\n\n")}

extension NoglobeAdmin {
${calls.map(fn).join("\n\n")}
}
`;
}

// ------------------------------------------------------------------------ PHP
function php({ calls }, head) {
  const T = (x) => ({ list: "array", map: "array", named: "array", int: "int", float: "float", bool: "bool", string: "string", any: "mixed" })[x.kind];
  const O = (a) => ((a.optional || a.type.optional) && T(a.type) !== "mixed" ? `?${T(a.type)}` : T(a.type));
  // An empty array has to become {} where names are expected.
  const value = (a) => (["map", "named"].includes(a.type.kind) ? `${a.optional || a.type.optional ? `$${camel(a.key)} === null ? null : ` : ""}(object) $${camel(a.key)}` : `$${camel(a.key)}`);
  const dict = (as, f) => (as.length ? `[${as.map((a) => `'${a.key}' => ${f(a)}`).join(", ")}]` : "[]");
  const fn = (c) => {
    const must = c.args.filter((a) => !a.optional), may = c.args.filter((a) => a.optional);
    const arg = (a) => `${T(a.type) === "string" && /(password|secret)$/.test(a.key) ? "#[\\SensitiveParameter] " : ""}${O(a)} $${camel(a.key)}`;
    const p = [...c.inPath.map((x) => `string $${camel(x)}`), ...must.map(arg), ...may.map((a) => `${arg(a)} = null`)];
    const out = c.response ? "array" : "void";
    const run = [`'${c.method}'`, `$this->path('${c.path}'${c.inPath.map((x) => `, $${camel(x)}`).join("")})`, dict(query(c), (a) => `$${camel(a.key)}`)];
    if (c.hasBody) run.push(dict(body(c), value));
    return `    /**
     * ${c.summary}.
     */
    public function ${c.name}(${p.join(", ")}): ${out}
    {
        ${out === "void" ? "" : "return "}$this->call(${run.join(", ")});
    }`;
  };
  return `<?php

// ${head}

declare(strict_types=1);

namespace Noglobe;

/** The calls of the API; see {@see Admin}. */
trait Calls
{
${calls.map(fn).join("\n\n")}
}
`;
}

// ----------------------------------------------------------------------- Ruby
function ruby({ calls }, head) {
  const fn = (c) => {
    const must = c.args.filter((a) => !a.optional), may = c.args.filter((a) => a.optional);
    const p = [...c.inPath.map(snake), ...must.map((a) => `${snake(a.key)}:`), ...may.map((a) => `${snake(a.key)}: nil`)];
    const hash = (as) => `{ ${as.map((a) => `"${a.key}" => ${snake(a.key)}`).join(", ")} }`.replace("{  }", "{}");
    const run = [`"${c.method}"`, `path("${c.path}"${c.inPath.map((x) => `, ${snake(x)}`).join("")})`];
    if (query(c).length) run.push(`query: ${hash(query(c))}`);
    if (c.hasBody) run.push(`body: ${hash(body(c))}`);
    return `# ${c.summary}.
def ${snake(c.name)}${p.length ? `(${p.join(", ")})` : ""}
  call(${run.join(", ")})
end`;
  };
  return `# frozen_string_literal: true

# ${head}
module Noglobe
  # The calls of the API; see Admin.
  module Calls
${calls.map((c) => lines(fn(c), "    ").replace(/^ +$/gm, "")).join("\n\n")}
  end
end
`;
}

export function more(m, head) {
  return [["csharp/src/Calls.cs", csharp(m, head)], ["swift/Sources/Noglobe/Calls.swift", swift(m, head)], ["php/src/Calls.php", php(m, head)], ["ruby/lib/noglobe/calls.rb", ruby(m, head)]];
}
