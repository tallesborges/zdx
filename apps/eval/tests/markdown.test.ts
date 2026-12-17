import { describe, expect, test } from "bun:test";
import { renderMarkdown } from "../public/markdown.js";

describe("markdown renderer", () => {
  test("renders headings, emphasis, lists, code, and tables", () => {
    const src = [
      "# Title",
      "Some **bold**, *em*, ~~old~~ and `code <x>`.",
      "",
      "- one",
      "  - nested `a`",
      "- two",
      "",
      "3. three",
      "4. four",
      "",
      "```ts",
      "const a = 1 < 2;",
      "```",
      "",
      "| A | B |",
      "|---|--:|",
      "| x | `y|z` |",
      "",
      "> quoted",
      "",
      "---",
    ].join("\n");
    const html = renderMarkdown(src);
    expect(html).toContain("<h1>Title</h1>");
    expect(html).toContain("<strong>bold</strong>");
    expect(html).toContain("<em>em</em>");
    expect(html).toContain("<del>old</del>");
    expect(html).toContain("<code>code &lt;x&gt;</code>");
    expect(html).toContain("<ul><li>one<ul><li>nested <code>a</code></li></ul></li><li>two</li></ul>");
    expect(html).toContain('<ol start="3"><li>three</li><li>four</li></ol>');
    expect(html).toContain('<pre class="md-pre" data-lang="ts"><code>const a = 1 &lt; 2;</code></pre>');
    expect(html).toContain('<th style="text-align:right">B</th>');
    expect(html).toContain(`<td style="text-align:right"><code>y|z</code></td>`);
    expect(html).toContain("<blockquote><p>quoted</p></blockquote>");
    expect(html).toContain("<hr>");
  });

  test("escapes raw HTML and never builds images or unsafe links", () => {
    const src = [
      '<img src="https://example.invalid/a.png" onerror="alert(1)"><script>alert(2)</script>',
      "![logo](https://example.invalid/logo.png)",
      "[bad](javascript:alert(3)) [file](src/app.ts#L4) [ok](https://example.com/a?b=1&c=2)",
      "See https://example.com/path, then <https://example.org>.",
    ].join("\n");
    const html = renderMarkdown(src);
    expect(html).not.toMatch(/<img|<script| onerror="|href="javascript/i);
    expect(html).toContain("&lt;img src=&quot;https://example.invalid/a.png&quot;");
    expect(html).toContain('<span class="md-link-off" title="src/app.ts#L4">file</span>');
    expect(html).toContain('<span class="md-link-off" title="javascript:alert(3)">bad</span>');
    expect(html).toContain('href="https://example.com/a?b=1&amp;c=2"');
    expect(html).toContain('rel="noopener noreferrer nofollow"');
    expect(html).toContain('href="https://example.com/path"');
    expect(html).toContain('href="https://example.org"');
    expect(html).toContain('<span class="md-muted">image:</span>');
  });

  test("places judge marks on rendered text using source offsets", () => {
    const src = "Intro\n\n- The **port is 8080** here\n- `cfg.port` sets it";
    const quote = "port is 8080";
    const a = src.indexOf(quote);
    const code = "cfg.port";
    const c = src.indexOf(code);
    const html = renderMarkdown(src, [
      { a, b: a + quote.length, cls: "yes on", i: 0 },
      { a: c, b: c + code.length, cls: "partly", i: 1 },
    ]);
    expect(html).toContain('<strong><mark class="yes on" data-mark="0">port is 8080</mark></strong>');
    expect(html).toContain('<code><mark class="partly" data-mark="1">cfg.port</mark></code>');
  });

  test("a mark across markup keeps visible text and drops syntax", () => {
    const src = "Uses **retries** and waits";
    const html = renderMarkdown(src, [{ a: 0, b: src.length, cls: "yes", i: 0 }]);
    expect(html).toBe(
      '<p><mark class="yes" data-mark="0">Uses </mark><strong><mark class="yes" data-mark="0">retries</mark></strong><mark class="yes" data-mark="0"> and waits</mark></p>',
    );
  });

  test("handles unclosed markup and very long lines without throwing", () => {
    const long = "x".repeat(5000);
    const html = renderMarkdown(`**open *also [link( \`tick\n${long}\n\`\`\`\nunclosed fence`);
    expect(html).toContain(long);
    expect(html).toContain("unclosed fence");
  });
});
