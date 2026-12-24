# PDF & Factur-X Generation

Render a PDF from a **JSON layout template** + a **JSON data** document, in-process — no headless browser, no wkhtmltopdf, no Node. The `PDF` class:

- `PDF.render(template, data, options?)` — an ordinary PDF.
- `PDF.facturx(template, data, xml, options?)` — a **PDF/A-3b Factur-X (EN 16931)** electronic invoice with the Cross-Industry-Invoice XML embedded (you supply the XML).
- `PDF.facturx_from_invoice(template, invoice, options?)` — the same PDF/A-3b Factur-X, but the CII XML **and** the visual totals/VAT breakdown are *generated* from a typed [invoice document](#typed-invoice-document) — no hand-written XML.

`pdf_render`, `pdf_facturx`, `pdf_facturx_from_invoice` and the other `pdf_*` functions are the same methods under their old names. They still run, and each one warns once per process that it is deprecated.

All three return the PDF as a **base64 string**. [`Bytes`](/docs/builtins/bytes) is a separate value and does not change what PDF returns. Save it with `file_write_base64(path, b64)`.

Need to *show* the document rather than download it? `PDF.preview(template, data)` gives you one **PNG per page** from the same template — see [Page previews](#page-previews).

> Looking for a finished invoice or quote to start from? See **[Invoice & Quote Templates](pdf-templates.md)** — eight ready-to-copy billing documents (compliant and minimal invoices, subscription billing, credit note, sectioned and optioned quotes) with their data files and previews.

---

## Quickstart

```soli
let template = slurp("pdf/invoice.json")
let data     = slurp("pdf/data.json")

# Plain PDF
let pdf = PDF.render(template, data)
file_write_base64("out/invoice.pdf", pdf)

# Factur-X PDF/A-3b (embeds your EN 16931 CII XML)
let xml = slurp("pdf/factur-x.xml")
let fx  = PDF.facturx(template, data, xml, { "profile": "en16931", "title": "Invoice 42" })
file_write_base64("out/facturx.pdf", fx)

# A page image, for a thumbnail or a preview pane
let thumbs = PDF.preview(template, data, { "width": 320 })
file_write_base64("public/previews/invoice.png", thumbs[0])

# Factur-X from a typed invoice — totals, VAT breakdown and CII XML are generated
let invoice = slurp("pdf/invoice.json")
let fx2 = PDF.facturx_from_invoice(template, invoice, { "profile": "en16931" })
file_write_base64("out/facturx.pdf", fx2)
```

---

## Functions

### PDF.render(template, data, options?)

Render a PDF from a JSON layout `template` and a JSON `data` document.

**Parameters:**
- `template` (String) — the layout template JSON.
- `data` (String) — the data document JSON (`{ "data": {...} }` or a bare object).
- `options` (Hash, optional) — see [Options](#options).

**Returns:** String — base64-encoded PDF bytes.

### PDF.response(template, data, options?)

Render **and** wrap as a ready HTTP response — return it straight from a controller action, no `file_write_base64` + redirect dance:

```soli
def download
  let tpl  = slurp("pdf/invoice.json")
  let data = Invoice.find(params["id"]).to_json()
  PDF.response(tpl, data, { "filename": "invoice-" + params["id"] + ".pdf" })
end
```

**Parameters:** as `PDF.render`, plus the optional `filename` option — when set, adds `Content-Disposition: attachment; filename="…"` (otherwise the browser renders the PDF inline).

**Returns:** Hash — `{ "status": 200, "headers": { "Content-Type": "application/pdf", … }, "body_base64": … }`. The `body_base64` key is decoded to the binary body by the server (available to any handler, not just PDFs).

### PDF.preview(template, data, options?)

Rasterise the same document to **PNG page images** — for a thumbnail grid, a preview pane, or a generated image asset. In-process, like everything else here: no headless browser and no poppler.

```soli
# One base64 PNG per page.
let pages = PDF.preview(template, data, { "dpi": 150 })
file_write_base64("out/page-1.png", pages[0])

# Or a thumbnail width — `width` wins over `dpi`.
# WebP is ~3x smaller than PNG for a page of type: 7.7 KB vs 25 KB here.
let thumbs = PDF.preview(template, data,
  { "width": 320, "format": "webp", "quality": 90 })

# Or write them straight to disk, and get the paths back.
let paths = PDF.preview(template, data,
  { "width": 320, "out_dir": "public/previews", "prefix": "invoice-42" })
# => ["public/previews/invoice-42-1.png", "public/previews/invoice-42-2.png"]
```

**Parameters:** as `PDF.render`, plus the [preview options](#preview-options).

**Returns:** Array<String> — one base64 PNG per rendered page, in page order. With `out_dir`, the paths written instead.

Previews rasterise the **layout engine's own draw model**, not PDF bytes. So they cover what the renderer produces — `PDF.render` and `PDF.from_markdown` input — and *not* a merged, filled, stamped or uploaded PDF, which exists only as bytes. See [Page previews](#page-previews) for what a preview cannot show.

Compose with the [Image](image.md) class for the rest: `Image.from_buffer(pages[0]).thumbnail(240).format("webp").to_buffer()`.

### PDF.preview_from_markdown(markdown, options?)

The Markdown counterpart of `PDF.preview`, mirroring `PDF.from_markdown`.

```soli
let pages = PDF.preview_from_markdown(slurp("README.md"), { "width": 600 })
```

**Returns:** Array<String> — as `PDF.preview`.

### PDF.preview_response(template, data, options?)

One page as a ready `image/png` response — the preview mirror of `PDF.response`.

```soli
def thumbnail
  let tpl  = slurp("pdf/invoice.json")
  let data = Invoice.find(params["id"]).to_json()
  PDF.preview_response(tpl, data, { "page": 1, "width": 480 })
end
```

**Parameters:** as `PDF.preview`, plus `page` (Int, default `1`) and `filename`. `pages` and `out_dir` are rejected — a response carries one image.

**Returns:** Hash — `{ "status": 200, "headers": { "Content-Type": "image/png" }, "body_base64": … }`.

### PDF.facturx(template, data, xml, options?)

Render the visual PDF, then embed the caller-provided CII `xml` and apply PDF/A-3b + Factur-X conformance (embedded `factur-x.xml`, `/AF` + name tree, sRGB OutputIntent, PDF/A + Factur-X XMP). **The library embeds the XML; it does not generate it.**

**Parameters:**
- `template`, `data` (String) — as above.
- `xml` (String) — your EN 16931 CII XML.
- `options` (Hash, optional) — the render options below plus `profile`, `title`, `author`, `subject`.

**Returns:** String — base64-encoded PDF/A-3b bytes.

### PDF.facturx_from_invoice(template, invoice, options?)

Render the visual PDF **and** generate the EN 16931 CII XML from a single typed [invoice document](#typed-invoice-document), then embed it (PDF/A-3b + Factur-X conformance). Line totals, the VAT breakdown, and the grand/amount-due totals are *computed* from the line items, so the human-readable PDF and the machine-readable XML can never disagree — which is the whole point of Factur-X.

The invoice is mapped onto the template's `${...}` paths (`invoice.*`, `company.*` (seller), `customer.*` (buyer), `items[]`, `discounts[]`, `charges[]`, `total.*`, `infos.*`) — see [Typed invoice document](#typed-invoice-document) for the field list.

**Parameters:**
- `template` (String) — the layout template JSON, using the paths above.
- `invoice` (String) — the typed invoice JSON.
- `options` (Hash, optional) — the render options below plus `profile`, `title`, `author`, `subject`.

**Returns:** String — base64-encoded PDF/A-3b bytes.

### PDF.invoice_data(invoice)

The data `PDF.facturx_from_invoice` hands its template, as a Hash: `invoice.*`, `company.*`, `customer.*`, `items[]`, `discounts[]`, `charges[]`, `total.*`, `infos.text`, `payment.*`, with the totals and VAT computed by the same code, to the cent. Show the totals in a page without computing them twice, or draw a preview that prints exactly what the Factur-X PDF will:

```soli
data = PDF.invoice_data(invoice_json)
print(data["total"]["due_amount"])                 # "€3126.28"
pages = PDF.preview(template, {"data": data}.to_json, {"width": 760})
```

**Parameters:** `invoice` (String) — the typed invoice JSON. An invalid one raises `PDF.invoice_data() invalid invoice: …`.

**Returns:** Hash — the render data. Amounts are formatted strings with the currency symbol; `payment.amount` is bare (`3126.28`).

### PDF.layout_map(template, data, options?)

Lay out a template and report **where every element landed**, without producing a PDF.

A visual editor cannot work this out for itself: a flowing element's position depends on everything before it, so only the layout engine knows it. This is what lets an editor hit-test the rendered page — it is what the [studio](/docs/builtins/pdf-studio) uses to make flowing elements clickable.

**Returns:** Array of Hash — one per *drawn* element: `path`, `kind`, `page` (0-based), `x`, `y`, `w`, `h` (points, top-left origin).

`path` addresses the element in the template (`content.3.content.0`), so several boxes can share one path: a `repeat` is authored once and drawn per item. Header and footer bands are excluded — they repeat on every page from their own cursor, so a single box would be misleading.

```soli
let boxes = PDF.layout_map(template, data, { "font_dirs": ["font"] })
boxes.each(fn(b) print("#{b["path"]} at #{b["x"]},#{b["y"]}"))
```

### PDF.from_markdown(markdown, options?)

Render a designed PDF straight from a **Markdown** string — *write prose, get a
PDF*. Headings, paragraphs, **bold**/*italic*/`code`/[links](#)/~~strike~~,
ordered & unordered (nested) lists, tables, fenced code blocks, blockquotes,
rules and images all map onto the layout engine's elements. No template to
author.

```soli
let md  = slurp("reports/quarterly.md")
let pdf = PDF.from_markdown(md, { "font_dirs": ["font"] })
file_write_base64("quarterly.pdf", pdf)
```

**Parameters:**
- `markdown` (String) — the Markdown source (CommonMark + tables, strikethrough, task lists).
- `options` (Hash, optional) — every [Option](#options) from the table below (`font_dirs`, `sign`, `pdfa`, `password`, …) **plus** theme overrides: `fonts` (Array — the font family, default `["titillium"]`), `fontSize` (body size, default 11), `lineHeight` (default 1.45), `headingColor`, `textColor`, `linkColor`, `codeColor` (all hex, no `#`).

**Returns:** String — base64-encoded PDF bytes. Composes with everything else, so `PDF.from_markdown(md, { sign: {…} })` gives a **signed** document from Markdown.

### PDF.fill(pdf, data, options?)

**Fill an existing PDF's form fields** (AcroForm) from data — the "take a
government/enterprise form and fill it programmatically" workflow that the render
builtins (which *write* PDFs) can't do. Sets text fields, checkboxes/radios and
choice fields.

```soli
# `pdf` is an app-root relative path, or base64 PDF bytes.
let filled = PDF.fill("forms/w9.pdf", {
  "full_name": "Ada Lovelace",
  "email":     "ada@example.com",
  "agree":     true          # checkbox: true/"yes"/"on"/"1" checks it
}, { "flatten": true })
file_write_base64("w9-filled.pdf", filled)
```

**Parameters:**
- `pdf` (String) — the source PDF: an app-root relative **path** to an existing file, or **base64** PDF bytes.
- `data` (Hash) — `{ field_name => value }`. Values are stringified; a bool drives a checkbox/radio's on/off state.
- `options` (Hash, optional) — `flatten` (Bool, default `false`): when `true`, bakes the values into static appearances, marks the fields read-only, and turns off the interactive form (`NeedAppearances`). When `false`, values are set and `NeedAppearances` is on, so viewers render them but the fields stay editable.

**Returns:** String — base64-encoded filled PDF. Errors if the PDF has no AcroForm (no fillable fields). Field names must match the form's own field names.

### PDF.merge(pdfs) · PDF.pages(pdf, selection) · PDF.stamp(pdf, text, options?)

Operate on **existing** PDFs — the toolkit half of the engine.

```soli
# Concatenate a cover + generated report + terms into one document.
let doc = PDF.merge([ "cover.pdf", report_b64, "terms.pdf" ])

# Keep a subset of pages ("1-3,7" range string, or [1,3,7]).
let excerpt = PDF.pages(doc, "1-3")

# Stamp a diagonal watermark on every page (or a subset).
let draft = PDF.stamp(doc, "DRAFT", {
  "opacity": 0.2, "color": "cc2222", "rotation": 45, "size": 60
})
```

- **`PDF.merge(pdfs)`** — `pdfs` is an array of PDF sources (each a **path** or **base64** bytes); returns them concatenated in order. Inherited page attributes (size, resources) are inlined so pages keep their look.
- **`PDF.pages(pdf, selection)`** — keep a subset: a range string `"1-3,7,9-11"` or an array `[1,3,7]` (1-based). Kept pages stay in their original order.
- **`PDF.stamp(pdf, text, options?)`** — draw `text` onto pages. Options: `pages` (range string / array; default all), `x`/`y` (points from bottom-left; default centered), `size` (default 48), `color` (hex, default grey), `rotation` (degrees, default 45), `opacity` (0–1, default 0.25). Ideal for `DRAFT`/`PAID`/`CONFIDENTIAL` watermarks.

All three take `pdf` as a **path or base64** and return base64.

### PDF.extract_facturx(pdf) · PDF.attachments(pdf)

Read a **received** e-invoice — the inverse of `PDF.facturx*`. Closes the loop:
you can now *process* incoming Factur-X / ZUGFeRD / XRechnung invoices, not just
emit them.

```soli
# Pull the embedded EN 16931 XML out of an invoice you received.
xml = PDF.extract_facturx("inbox/supplier-invoice.pdf")
if xml.present?
  invoice = Xml.parse(xml)
  # the ram: prefix resolves through the declarations on the root element
  seller = invoice.at_xpath("//ram:SellerTradeParty/ram:Name").text
  total = invoice.at_xpath("//ram:GrandTotalAmount/text()")
  print("#{seller}: #{total}")
end

# Or list every embedded file.
for file in PDF.attachments(pdf)
  print("#{file["name"]} — #{file["mime"]} (#{file["size"]} bytes)")
end
```

- **`PDF.extract_facturx(pdf)`** — returns the embedded invoice XML as a **String**, or **null** if the PDF carries none. Matches the standard attachment names (`factur-x.xml`, `zugferd-invoice.xml`, `xrechnung.xml`, …).
- **`PDF.attachments(pdf)`** — returns an array of `{ "name", "mime", "size", "base64" }`, one per embedded file (decode `base64` for the bytes). Reads the `/EmbeddedFiles` name tree, falling back to `/AF`.

### PDF.text(pdf, options?)

The text of a PDF — one you received or one you made — for search, indexing or an LLM prompt.

```soli
text = PDF.text("inbox/contract.pdf")            # every page, separated by a form feed
PDF.text(pdf, {"pages": "2-3"})                  # some pages: a range string or [2, 3]

# An uploaded file carries its bytes as base64 in "data".
file = find_uploaded_file(req, "document")
pages = PDF.text(file["data"], {"per_page": true})   # ["page 1 text", "page 2 text", …]

pages.each_with_index do |page, i|
  Chunk.create({"document": doc._key, "page": i + 1, "text": page})
end
```

- **`pdf`** is a **path or base64**, like every `pdf_*` function.
- Returns a **String**, pages separated by a form feed (`"\u000c"`, as `pdftotext` does), or an **Array** of page strings with `per_page: true` — the easier way to work page by page. A `pages` selection keeps the order you give it; a page the document does not have raises.
- Lines come back in reading order, rebuilt from where each string lands on the page: words keep their spaces, a table row stays on one line, and a wider vertical gap becomes an empty line. Text drawn inside form XObjects (letterheads, stamped overlays) is read too. Ligatures (`ﬁ`, `ﬂ`) are spelt out.
- **Limits.** A scanned page is an image: it has no text and comes back empty (no OCR). Two text columns side by side are read line by line across both columns. A font with neither a usable encoding nor a `/ToUnicode` map gives what its codes mean in the standard encoding. A PDF that needs a password to open raises; one encrypted with an empty user password reads normally.
- Not on the Cloudflare Workers build (no `pdf_*` function is).

### PDFs you did not make

An uploaded PDF is untrusted input: a few kilobytes can be written to loop forever or to fill memory. The functions that read one refuse it with an error you can catch:

- A page, form or attachment tree that loops back on itself is read once through.
- What the file inflates to is bounded: its cross-reference and object streams while it is opened, encrypted files included, then all the attachments read out of it, each up to `SOLI_PDF_MAX_INFLATED_BYTES` (default 256 MiB). The object streams may hold one object for each 64 bytes of it, 4 million by default. Past it the call raises and names the variable.
- Objects written on top of one another, so that a small file reads as a large one, are refused.
- `PDF.text` reads up to 2,000,000 drawing operations and 64 MB of content and of text for a page, 1,000,000 operands for one operation, 64 MB of text for the document, and 32 MB of the character maps of its fonts.
- `PDF.pages` reads a range such as `"1-9999999"` up to page 1,000,000 and refuses a selection of more than 2,000,000 pages.

The limits bound memory, not time: read large uploads in a background job rather than in the request.

### PDF.sign(pdf, options) · PDF.verify(pdf)

Sign an **existing** PDF, and verify signatures on one you received.

```soli
# Sign a PDF you already have (a merged pack, a filled form, a received doc).
let signed = PDF.sign("contract.pdf", {
  cert: slurp("certs/signer.pem"),
  key:  slurp("certs/signer.key"),
  reason: "Approved",
  appearance: { page: 1, x: 360, y: 40, width: 190, height: 64 }   # optional visible block
})

# Verify the signatures on an incoming PDF.
for sig in PDF.verify(received_pdf)
  print("#{sig["field"]}: valid=#{sig["valid"]} covers_document=#{sig["covers_document"]} by #{sig["signer"]}")
end
```

- **`PDF.sign(pdf, options)`** — the standalone sibling of the [`sign`](#digital-signatures-pades) render option: `pdf` is a **path or base64**, and `options` is the sign config directly (`cert`, `key`, `chain?`, `reason?`, `location?`, `name?`, `contact?`, `tsa?`, `appearance?`, `field?`, `incremental?`, `stamps?`). Returns base64. Composes with the toolkit — `merge → sign`, `fill → sign`. Signing a PDF that is **already signed** adds a signature and keeps the earlier ones valid — see [Several signatures](#several-signatures).
- **`PDF.verify(pdf)`** — returns an array of `{ field, valid, covers_document, signer, reason?, signed_at? }`, one per signature. **`valid`** means the CMS signature verifies against its embedded certificate **and** the document's ByteRange digest matches — i.e. the content is authentic and unmodified. It does **not** assert certificate *trust* (whether the issuer is a trusted CA). `covers_document` is true when the signature spans the whole file: its `/ByteRange` starts at byte 0, ends at the end of the file, and the one span it leaves out is exactly that signature's own `/Contents` string. A range that ends at EOF but skips the head of the file, or leaves out anything else, is `covers_document: false`. A malformed `/ByteRange` (negative, overlapping, past the end) is not reported as a signature, and a PDF the parser cannot read raises instead of crashing the request.

### Options

| Key | Type | Default | Meaning |
|---|---|---|---|
| `font_dirs` | Array<String> | `["font"]` | Directories to load fonts from. No fonts are bundled. |
| `fetch_images` | Bool | `true` | Fetch `http(s)` images (`false` = offline/deterministic). Fetches go through the same SSRF guard as `HTTP.*` — loopback/private/reserved addresses are refused, the resolved address is pinned (DNS-rebinding safe), each redirect hop is re-validated — and a body over 20 MiB is rejected. |
| `profile` | String | `en16931` | *(Factur-X)* Factur-X profile. |
| `title` / `author` / `subject` | String | — | Document metadata (PDF Info dictionary). Works for `PDF.render` too; the plain-render title defaults to `"invoice"` when unset. |
| `stationery` | String | — | Path (app-root relative) to a **letterhead PDF** drawn beneath every page's content. Page 1 uses the letterhead's first page; later pages use its second page when present, else the first. A missing file is an error. The letterhead is scaled to the page size, and a template `background` fill paints over it. |
| `attachments` | Array | — | Files embedded into the reader's attachments panel: `[{ "path": "exports/data.csv", "name"?, "mime"? }]` (paths app-root relative; missing file = error; MIME guessed from the extension when omitted). Composes with Factur-X — `factur-x.xml` and your attachments coexist in the name tree and `/AF`. |
| `password` / `owner_password` | String | — | Password-protect the PDF (**AES-128**). `password` is required to open the document; `owner_password` lifts restrictions (defaults to `password`). **Incompatible with `PDF.facturx*`** — PDF/A forbids encryption. |
| `permissions` | Array | all | With a password set, the actions the user password permits: any of `["print", "copy", "modify", "annotate"]`. Empty (default) allows everything — a pure open-password. |
| `pdfa` | Bool | `false` | *(PDF.render / PDF.response)* Emit **PDF/A-3b** (archival conformance: sRGB OutputIntent, XMP `pdfaid` metadata, PDF 1.7) without any Factur-X payload — for legal-archiving mandates on documents that aren't invoices. Incompatible with `password` (PDF/A forbids encryption); `PDF.facturx*` reject it (they are already PDF/A). **Composes with a `tagged` template** — the output then declares PDF/A-3b *and* PDF/UA-1 (accessible + archival). Attachments compose. |
| `sign` | Hash | — | **Digitally sign** the PDF (PAdES) — see [Digital signatures](#digital-signatures-pades). `{ "cert", "key", "chain"?, "reason"?, "location"?, "name"?, "contact"? }`. Works on `PDF.render`, `PDF.response`, and `PDF.facturx*` (signed e-invoices). Incompatible with `password` (a signed PDF must not be encrypted). |

### Preview options

Only `PDF.preview*` reads these.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `dpi` | Number | `96` | Rasterisation density; scale is `dpi / 72`. A4 comes out 794×1123 at 96, 1240×1754 at 150. Capped at 600. |
| `width` / `height` | Int (px) | — | Exact output size in pixels. **Either one overrides `dpi`**; given both, the page is scaled to *fit inside* the box with its aspect ratio preserved. Capped at 8192 per axis. |
| `pages` | Array\|String | all | Which pages to rasterise, 1-based — `[1, 3]` or `"1-3,7"`, the same selection `PDF.pages` takes. Asking for a page past the end is an error, not a short array. |
| `out_dir` | String | — | Write PNG files here (app-root relative, jailed) and return their paths instead of base64. |
| `prefix` | String | `"page"` | Base file name under `out_dir`. One page gives `<prefix>.png`; several give `<prefix>-1.png`, `<prefix>-2.png`, … Must be a plain file name — no path separators. |
| `page` | Int | `1` | *(PDF.preview_response only)* Which page the response carries. |
| `format` | String | `"png"` | `"png"`, `"webp"` or `"jpeg"`. **Reach for `webp`** — see below. The written file and the response `Content-Type` follow it. |
| `quality` | Int | `90` | 1&ndash;100, for `webp` and `jpeg`. Ignored by `png`, which is lossless. |

`font_dirs` and `fetch_images` work as they do for `PDF.render`. `stationery`, `attachments`, `password`, `pdfa` and `sign` are **accepted but ignored**, so one options hash can drive both the PDF and its preview. The two that change what you would see — `stationery` and `sign` — warn once per process; the rest cannot alter a pixel, so they pass quietly.

---

## Page previews

`PDF.preview` gives the layout engine a second backend: instead of emitting PDF operators it paints the same laid-out page into pixels. That has three consequences worth knowing.

**It is the same layout.** A preview is not an approximation of the PDF from a separate renderer — it is the identical draw model, measured with the identical font metrics. What you see is where the text will be.

**It only covers what the engine renders.** `PDF.merge`, `PDF.pages`, `PDF.fill`, `PDF.stamp` and an uploaded PDF all produce *bytes*, and rasterising those would need a PDF interpreter. Preview the template instead, before those steps.

**A few things cannot appear**, and none of them fails the render:

| Option | Why not | Warns |
|---|---|---|
| `stationery` | The letterhead is composited onto emitted PDF bytes. The preview shows your content without it. | yes |
| `sign` | The signature is applied to emitted bytes, so a visible signature appearance is missing. | yes |
| `attachments` | Embedded files are not drawn on a page. | no |
| `password` | A preview image is plaintext by nature. | no |
| `pdfa` | Metadata and OutputIntent only — no visual effect. | no |

Only the two that change what you would see say anything, and each says it once per process — a preview endpoint runs this on every request, and three lines per thumbnail is a log, not a warning.

Two smaller divergences from a PDF viewer: colour/bitmap glyph fonts (CBDT/sbix/COLR) are not drawn, and hairlines below one device pixel are anti-aliased rather than snapped, so very thin table rules read a little differently at low `dpi`. Raise `dpi` if that matters.

### WebP is three times smaller

A document page is mostly flat colour and crisp type — exactly what PNG is bad at and WebP is good at. Measured on the `invoice` sample:

| | PNG | WebP q90 | WebP q80 |
|---|---|---|---|
| A4 at 150 dpi | 165 KB | **51 KB** | 41 KB |
| A4 at 96 dpi | 93 KB | **28 KB** | — |
| 320 px thumbnail | 25 KB | **7.7 KB** | — |

At `quality: 90` the type stays crisp — there is no visible ringing on body text at 150 dpi. If a preview is going over the network, `{ "format": "webp", "quality": 90 }` is very likely the right setting, and `png` is the default only because lossless and universal is the safer thing to default to.

Encoding goes through libwebp, the same encoder `Image.format("webp")` uses — the `image` crate's own WebP encoder is lossless-only and would give up most of that saving. `jpeg` is accepted for completeness; it has no alpha (the page is flattened onto the paper colour) and is worse than WebP at this kind of content.

**Limits.** Because `dpi` and `width` usually come from a request, each is capped: `SOLI_PDF_PREVIEW_MAX_DPI` (600), `SOLI_PDF_PREVIEW_MAX_DIMENSION_PX` (8192), `SOLI_PDF_PREVIEW_MAX_PAGES` (64), `SOLI_PDF_PREVIEW_MAX_PIXELS` (40 000 000 per page). An A4 at 600 dpi is already a 140 MB pixmap.

**Writing files.** `out_dir` resolves through the same jail as `file_write_base64`, and `prefix` must be a plain file name. Under `soli run` and `soli test` no jail is installed, so paths resolve against the working directory exactly as `File.write` does — that is what lets `scripts/gen_pdf_previews.sl` regenerate the documentation gallery.

---

## Digital signatures (PAdES)

Pass a `sign` option to **cryptographically sign** the rendered PDF with a
detached CMS signature (PAdES baseline, `ETSI.CAdES.detached`). A reader (Adobe
Acrobat, Okular, `pdfsig`) can then confirm *who* issued the document and that it
**hasn't been modified since**. The signature is built in-process — no external
signing service — and layers on top of every other feature, including Factur-X,
so you can emit an invoice that is **archival (PDF/A-3b), machine-readable
(EN 16931 CII XML) and signed** in a single call.

```soli
# Sign a plain PDF.
pdf = PDF.render(template, data, {
  sign: {
    cert: slurp("config/certs/signer.pem"),   # signer certificate (PEM or path)
    key:  slurp("config/certs/signer.key"),   # private key (PEM or path)
    reason:   "Invoice issued",
    location: "Paris, FR",
    name:     "ACME SARL",
    contact:  "billing@acme.fr"
  }
})

# Sign a Factur-X e-invoice — the flagship: archival + machine-readable + signed.
pdf = PDF.facturx_from_invoice(template, invoice, {
  sign: { cert: signer_pem, key: signer_key }
})
```

**`sign` keys**

| Key | Required | Meaning |
|---|---|---|
| `cert` | ✓ | The signer's X.509 certificate. An inline PEM string, or an app-root relative path to a PEM/DER file. |
| `key` | ✓ | The private key. **RSA** (PKCS#1 or PKCS#8) or **EC P-256** (PKCS#8) PEM/DER. Inline string or path. |
| `chain` | — | Array of intermediate-certificate PEMs to embed so verifiers can build the trust path. |
| `tsa` | — | URL of an [RFC 3161](https://www.rfc-editor.org/rfc/rfc3161) Time-Stamp Authority. When set, the signature is timestamped (PAdES-**B-T**) — see below. Requires network access at sign time. |
| `appearance` | — | Draw a **visible** signature block (name, "Digitally signed", date, reason, location): `{ "page"?: 1, "x"?, "y"?, "width"?, "height"?, "image"? }` in points from the page's bottom-left. `image` is a handwritten signature — a `data:image/png;base64,…` URL (what a canvas `toDataURL()` gives) or bare base64 PNG/JPEG/WebP, never a path — drawn above a small name + date caption, transparency kept. Omit `appearance` for an invisible-but-valid signature. |
| `field` | — | Name of the signature field. If the PDF has an **empty signature field** of that name (placed by an authoring tool or a previous step), the signature fills it — its page and rectangle are used and the block is drawn there. Otherwise a field of that name is created. Default: the first free `Signature1`, `Signature2`, … A field that is already signed is refused. |
| `stamps` | — | More places to draw the same signature block — initials on each page, a second signature line: an array of `{ "page", "x", "y", "width", "height" }` in points. Each is a locked `/Stamp` annotation added in the same update as the signature, so the one signature covers them all: moving or removing one afterwards breaks it. The image is `appearance.image`. A page past the end is an error. |
| `incremental` | — | `true` appends the signature as an incremental update even when the PDF has no signature yet (it always does when one exists), leaving the original bytes untouched. |
| `reason` / `location` / `name` / `contact` | — | Human-facing metadata shown in the reader's signature panel. |

**What it produces.** A **PAdES-B-B** signature: SHA-256 digest, RSA or ECDSA
(P-256), with the standard signed attributes (content-type, message-digest,
signing-time, and the ESS `signing-certificate-v2` that binds the signature to
this exact certificate). The signature covers the whole document except its own
signature value, so any later edit invalidates it.

**Trusted timestamp (PAdES-B-T).** Add a `tsa` URL to have the signature
timestamped by a Time-Stamp Authority: the signature value is hashed and sent to
the TSA (`application/timestamp-query`), and the returned RFC 3161 token is
embedded as an unsigned attribute — independent proof the signature existed at a
given time, resilient to the signer's certificate later expiring.
The `tsa` URL is SSRF-checked like any outbound request (a private or loopback
TSA is refused, redirects are re-validated) and the reply is capped at 1 MiB.

```soli
pdf = PDF.render(template, data, {
  sign: {
    cert: signer_pem, key: signer_key,
    tsa: "http://timestamp.digicert.com"   # any RFC 3161 TSA
  }
})
```

### Several signatures

Sign a signed PDF again and the new signature is added as an **incremental
update**: the bytes already signed are kept exactly as they were, and only the
new signature, its field and the changed form and page objects are appended
after them. Each earlier signature still covers what it signed, so a contract
can collect signatures in turn — and every one of them verifies.

```soli
contract = PDF.from_markdown(terms)
contract = PDF.sign(contract, { cert: alice_pem, key: alice_key, name: "Alice",
                                appearance: { x: 40, y: 40, width: 180, height: 60,
                                              image: params["signature"] } })   # canvas data URL
contract = PDF.sign(contract, { cert: bob_pem, key: bob_key, name: "Bob",
                                appearance: { x: 320, y: 40, width: 180, height: 60 } })

PDF.verify(contract)
# [{ field: "Signature1", valid: true, covers_document: false, signer: "…", … },
#  { field: "Signature2", valid: true, covers_document: true,  signer: "…", … }]
```

Only the **last** signature has `covers_document: true`; an earlier one covers
its own revision — the file as it was when it was signed. What came after it is
the later signatures' updates. Readers (Acrobat, `pdfsig`) show each signature
as valid and the earlier ones as "not total document signed", which is the
expected state for a document signed by several parties.

One signer, several places — initials on every page plus the signature at the
end — is one signature with `stamps`, not one signature per place:

```soli
PDF.sign(contract, { cert: seal_pem, key: seal_key, name: "Alice",
                     appearance: { page: 3, x: 60, y: 90, width: 180, height: 60, image: drawn },
                     stamps: [{ page: 1, x: 480, y: 40, width: 80, height: 30 },
                              { page: 2, x: 480, y: 40, width: 80, height: 30 }] })
```

Place empty signature fields first and sign into them by name with `field:`;
the signer then never chooses where the block goes.

`PDF.stamp`, `PDF.merge`, `PDF.fill` and the other editing builtins rewrite the
whole file, so running one **after** a signature invalidates it: stamp, merge
and fill first, sign last.

**Key handling.** Read the certificate and key from files or env — never from
request data — and keep the private key out of source control. Soli reads the
material you pass and never logs it.

**Notes & limits.**

- **Incompatible with `password`** — a signed PDF must not be AES-encrypted; set one or the other.
- The signer certificate must chain to a root the *verifier* trusts for a "trusted" badge; a self-signed cert still verifies as *valid + unmodified*, just untrusted.
- Several signatures are supported (incremental updates, above); an encrypted PDF is refused. Certification signatures (DocMDP: "no changes allowed") and long-term-validation (LTV) data — embedded OCSP/CRL responses for offline verification years later — are planned follow-ups.

---

## Storing a PDF on a model

The builtins return base64, so persisting a generated PDF is a question of *where the bytes live* — three options, lightest commitment last.

### Uploader (recommended)

Declare an [uploader](models.md#uploaders) and attach the generated bytes — Soli stores the blob in SoliDB, keeps only its id on the document, and serves it back. No HTTP upload is involved; `attach_<field>` just needs a file hash:

```soli
class Invoice < Model
  uploader("pdf", {
    "multiple":      false,
    "content_types": ["application/pdf"],
    "max_size":      10_000_000,
    "collection":    "invoice_pdfs"
  })

  # Render the Factur-X for this record and file it as the `pdf` attachment.
  def store_pdf(template, invoice_json)
    let pdf = PDF.facturx_from_invoice(template, invoice_json, { "profile": "en16931" })
    this.attach_pdf({
      "data":         pdf,                          # pass base64 as-is — stored as raw bytes (decoded automatically)
      "filename":     "invoice-#{this.number}.pdf",
      "content_type": "application/pdf",
      "size":         Base64.decode(pdf).length()   # raw byte count, for the max_size cap
    })
  end
end
```

Add `uploads("invoices")` to `config/routes.sl` and the file is served at `/invoices/:id/pdf`; `this.pdf_url()` returns the link. `detach_pdf()` removes it, and deleting the record cleans up the blob.

### Direct blob storage

Skip the DSL and keep the blob id yourself:

```soli
let client  = Solidb(getenv("SOLIDB_HOST"), getenv("SOLIDB_DATABASE"))
let blob_id = solidb_store_blob(client, "invoice_pdfs", pdf,
                                "invoice.pdf", "application/pdf")
invoice.update({ "pdf_blob_id": blob_id })

# read it back (returns base64)
let stored = solidb_get_blob(client, "invoice_pdfs", invoice.pdf_blob_id)
```

### Inline field

Simplest — store the base64 string straight on the document:

```soli
invoice.update({ "pdf": pdf })
```

Fine for small, occasional PDFs. Avoid it when the PDFs are large or you query that collection often: every read of the record carries the full base64 (a 135 KB PDF ≈ 180 KB of text). Blob storage keeps the document lean and the bytes out of band.

---

## Template reference

A template has five top-level keys:

```json
{
  "fonts":   ["titillium"],
  "options": { "header_height": 0, "watermark": { "text": "PAID" } },
  "header":  [],
  "footer":  [],
  "content": []
}
```

| key | type | meaning |
|---|---|---|
| `fonts` | `string[]` | Families to load; the first is the primary text face, the rest are fallbacks. |
| `options` | object | Document options — see below. |
| `header` | element[] | Drawn in the reserved top band on every page. Elements interpolate `${...}`, may use `#PAGE#`/`#PAGES#`, and **data-bound elements** (`table`, `repeat`, `chart`) see the document data. The band never paginates: content that overflows `header_height` just spills. |
| `footer` | element[] | Drawn in the bottom band on every page (may use `#PAGE#`/`#PAGES#`). Supports `paragraph`, `hr`, `image` (all three advance the band cursor), `move`, and `rect`/`line`/`ellipse` (drawn at the cursor — position them with `move`, which also grows the reserved band height). |
| `content` | element[] | The page body, laid out top to bottom. |

### Document options

```json
"options": {
  "header_height": 0,
  "watermark": { "text": "PAID", "angle": 45, "color": "e8c4c4", "fontSize": 96, "fontWeight": "bold" }
}
```

| key | type | default | meaning |
|---|---|---|---|
| `header_height` | number (pt) | `0` | Height of the reserved header band. |
| `margins` | number \| object | `56.693` (20 mm) | Page margins (pt). |
| `page` | string \| object | `a4` | Page size: a preset (`a4`/`letter`/`legal`/`a5`/`a3`) or `{ width, height }` in pt. |
| `orientation` | string | `portrait` | `landscape` swaps width/height. |
| `background` | string | — | Page background fill (hex, no `#`) painted behind every page, beneath any watermark and content. Omit for white paper. |
| `backgroundImage` | object | — | A full-page background image `{ "src": …, "pages"?: "all"/"first"/"last"/[…], "opacity"?: 0–1 }` — a cover photo or branded page. Drawn stretched to the page, above the `background` fill and below the watermark/content. `src` is any `image` source (URL/`file://`/`data:`). `opacity` (default `1`) fades it into a soft wash — set e.g. `0.15` for a faint stationery tint behind the content (clamped to `0`–`1`). |
| `watermark` | object | — | A diagonal stamp (e.g. `PAID`, `DRAFT`). Centered behind the content of every page by default; position, layering and page-scope are configurable. |
| `tagged` | bool | `false` | Emit a **tagged (accessible)** PDF — see [Accessible / tagged output](#accessible--tagged-output). Composes with `pdfa` **and** Factur-X: a tagged archival/e-invoice document declares PDF/UA-1 too. |
| `lang` | string | `en-US` | BCP-47 document language (e.g. `fr-FR`) written to the catalog. Used with `tagged`. |

**`page`** is a preset name (`a4`, `letter`, `legal`, `a5`, `a3`) or a custom
`{ "width": …, "height": … }` in points; **`orientation`: "landscape"** swaps the
two. **`margins`** is either a single number (all four sides) or an object overriding
individual sides; unset sides keep the 20 mm default. The **top** margin is the
gap above the header, the **bottom** margin the gap below the footer; `header_height`
reserves the header band below the top margin and the footer band auto-sizes above
the bottom margin. Lengths are points (1 mm ≈ 2.835 pt; A4 = 595×842 pt).

```json
"options": { "margins": { "top": 90, "left": 70, "right": 70, "bottom": 80 } }
"options": { "margins": 40 }
```

**`watermark`** fields:

| field | default | meaning |
|---|---|---|
| `text` | — | The stamp text (required). |
| `angle` | `45` | Rotation in degrees. |
| `color` | light grey | Hex fill, no `#`. |
| `fontSize` | `96` | Point size. |
| `fontWeight` | `bold` | `normal` / `bold`. |
| `front` | `false` | Draw **on top** of the content (an overlay) instead of behind it — use this so panels/images can't hide it. |
| `x` / `y` | page center | Explicit center point (pt). |
| `anchor` | `center` | Vertical placement when `y` is unset: `top` / `center` / `bottom`. |
| `pages` | `all` | Which pages to stamp: `"all"` / `"first"` / `"last"`, or a list of 1-based page numbers (`[1, 3]`). |

```json
"options": { "watermark": { "text": "PAID", "front": true, "anchor": "top", "pages": "first" } }
```

**Per-table watermark.** A `table` element can carry its own `watermark` (same
fields) — it's stamped centered over *that table's* box, always on top, so you can
mark a single table `PAID`/`VOID` without touching the rest of the page (`front`
and `pages` are ignored here — the stamp follows the table):

```json
{ "type": "table", "data": "items", "rows": [ ... ],
  "watermark": { "text": "PAID", "fontSize": 104, "color": "e8c4c4" } }
```

### Accessible / tagged output

Set `"tagged": true` (with an optional `"lang"`) to emit a **tagged PDF**: the
renderer wraps each piece of content in marked content with a **semantic role**
and adds the document structure assistive tech relies on — a `StructTreeRoot`,
`MarkInfo`, a `ParentTree`, per-page `StructParents`, logical tab order
(`/Tabs /S`), the document `/Lang`, and an XMP `pdfuaid` identifier.

```json
"options": { "tagged": true, "lang": "fr-FR" }
```

Roles are derived from the template:

| Content | Structure role |
|---|---|
| A bookmarked paragraph (`bookmark` / `bookmarkLevel`) | `H1`…`H6` (level = `bookmarkLevel`) |
| Any other paragraph | `P` |
| An `image`, `qr` or `barcode` | `Figure` (with `/Alt` from the image's `alt`) |
| Rules, watermarks, background art, running header/footer | `Artifact` (screen readers skip them) |

Give every meaningful `image` an `alt` — a `Figure` without alt text fails
PDF/UA, so a tagged render **warns** for each image missing one:

```json
{ "type": "image", "value": "logo.png", "width": 120, "alt": "Acme logo" }
```

Headings, paragraphs, figures, **lists** (`L › LI › LBody`) and **tables**
(`Table › TR › TD/TH`, with a `/Scope` on header cells) are all mapped to real
structure. A tagged document rendered with `pdfa` (or via `PDF.facturx*`)
validates as **both PDF/A-3b and PDF/UA-1** — checked in CI with the
[veraPDF](https://verapdf.org) reference validator.

**Tagging composes with PDF/A and Factur-X.** Set `options.tagged` together with
the `pdfa` option (or use `PDF.facturx*`) and the output carries **both** the
PDF/A-3b (`pdfaid`) and PDF/UA-1 (`pdfuaid`) identifiers over a single structure
tree — one file that is accessible, archival and (for Factur-X) machine-readable
at once. The tagging pass runs first; the PDF/A pass then merges the PDF/UA
identifier into the conformance metadata.

### Elements

Each element has a `type`. Lengths are in points (A4 = 595×842 pt).

**paragraph** — wrapped, aligned text; advances the cursor down. `options` accepts `alignment` (`left`/`right`/`center`/`justify`), `fontSize`, `fontWeight`, `italic`, `mono`, `color` (hex, no `#` — applies to the whole paragraph), `underline`/`strike` (bool — drawn in the text color), `lineHeight` (multiplier, engine default 1.2), `spacing` (pt gap added below the block — replaces trailing `move` elements), `minSpaceBelow` (keep-together: the paragraph only starts on this page if that many points remain below it — put it on headings so they're never orphaned at a page bottom), `link`/`linkTo`, `bookmark` + `bookmarkLevel`, and `anchor`. For per-run styling (mixed colors/weights on one line) use `spans` instead of `value`.

`justify` distributes the leftover width across word gaps; the paragraph's **last line stays left-aligned**. It works on both plain-`value` and `spans` paragraphs.

```json
{ "type": "paragraph", "value": "Invoice ${invoice.number}",
  "options": { "alignment": "left", "fontSize": 24, "fontWeight": "bold", "color": "0f766e" } }
```

**move** — relative cursor move. Positive `y` = down, negative `y` = up; positive `x` = right.

```json
{ "type": "move", "x": 0, "y": 24 }
```

**at** — place `content` at an absolute position on the page, then restore the flow cursor so the surrounding document is untouched. `x` and `y` are measured from the page's **top-left corner**, not from the margin, because a canvas addresses the whole sheet. `width` sets the wrap width (default: from `x` to the right margin).

Everything else in the language is a top-to-bottom flow, which is right for documents that grow with their data but cannot say "this sits here". `at` is the escape hatch, and the element the [visual studio](/docs/builtins/pdf-studio) compiles to: because the cursor is restored, each placed item is independent — moving one can never shift another.

```json
{ "type": "at", "x": 40, "y": 120, "width": 220, "content": [
  { "type": "box", "fill": "1B3A6B", "padding": 12, "content": [
    { "type": "paragraph", "spans": [ { "text": "Placed here", "color": "FFFFFF" } ] }
  ] }
] }
```

Coordinates are clamped to the page, so a stale or dragged-off value lands at the edge rather than vanishing into negative space. Mixing `at` with ordinary flow content in the same document is fine and common: a flowing invoice body with an absolutely placed logo or stamp.

**box** — a container that lays out `content` inside optional `padding`, then paints its `fill`/`border` **at the size the content actually measured**, and advances the cursor below itself. This is the block primitive for panels, callouts, totals blocks and signature areas: unlike `rect`, it needs no hand-computed height and no compensating `move`, so the panel keeps fitting when the text changes. Boxes **nest**, and children wrap at the box's padded inner edge rather than the page margin.

`padding` is a number or per-side `{top,right,bottom,left}`; `width` defaults to the remaining width of the layout region; `gap` leaves space below the box after it closes. `fill`, `border`, `borderWidth`, `radius` and `dash` behave as on `rect`.

```json
{ "type": "box", "fill": "F7F9FC", "border": "D7E0EC", "borderWidth": 0.8,
  "radius": 4, "padding": 14, "gap": 16, "content": [
  { "type": "paragraph", "value": "Payment", "options": { "fontWeight": "bold" } },
  { "type": "paragraph", "value": "IBAN ${payment.iban}", "options": { "fontSize": 9 } }
] }
```

A box whose content spans a page break omits its background and border (and records a warning) rather than painting them on the page the content has already left. Keep decorated boxes to blocks that fit a page; use an undecorated box, or plain flow, for content that must paginate. Build one visually in the [layout editor](/docs/builtins/pdf-editor).

**columns** — a multi-column flow block. Children fill column 1 to the bottom of the content region, then column 2, and so on (**sequential fill**); full-width flow resumes below. `count` (1–6, default 2) and `gap` (pt, default 12). A `page_break` inside is a **column break**; overflowing the last column starts a new page and restarts the set (the running header repeats). Paragraphs, lists, images, **tables and charts** all flow inside — a table that overflows a column continues in the next one with its header repeated. Nested `columns` are flattened.

```json
{ "type": "columns", "count": 2, "gap": 22, "content": [
  { "type": "paragraph", "value": "flows down column 1, then into column 2…" },
  { "type": "list", "items": ["lists flow too"] }
] }
```

**page_break** — force a new page at this point in the content flow (finishes the current page — footer included — and starts the next one with its header band). Replaces the old `{ "type": "move", "y": 3000 }` overflow trick. A trailing `page_break` with nothing after it leaves a final blank page.

```json
{ "type": "page_break" }
```

**image** — draw at the cursor. Sizing: `width` only → height derives from the aspect ratio; `height` only → width derives; **both** → the image scales to fit inside the `width`×`height` box ("contain", aspect preserved, never stretched). `value` is an `http(s)` URL, `file://` path, or `data:` URI. `alt` supplies the figure's alt text for [tagged output](#accessible--tagged-output). The cursor is not advanced, unless `"flow": true`: then the image is laid out as a paragraph is — on the next page when it does not fit on this one, capped to the width left, the cursor moved below it (an image inside `columns` always flows). Raster formats (PNG, JPEG, WebP, GIF) **and SVG** are accepted — SVG is auto-detected and embedded as a PDF Form XObject (real vectors, not a pixmap), so a logo stays sharp at any placed size (`<text>` in the SVG uses the fonts from `font_dirs`). `http(s)` SVGs obey `fetch_images` like any other image. In an inline SVG `data:` URI, write colors as either a literal `#` (`fill='#0f766e'`) or the URL-encoded `%23` (`fill='%230f766e'`) — both work; SVG percentages like `width='50%'` are left intact.

```json
{ "type": "image", "value": "https://acme.example/logo.png", "width": 100 }
{ "type": "image", "value": "file://brand/logo.svg", "width": 120, "alt": "Acme logo" }
{ "type": "image", "value": "file://charts/q3.svg", "width": 480, "flow": true }
```

A music score goes in as flow images, a system each: see [Music notation](/docs/eui/widgets-data#w-music-notation) (`score_pdf_images`).

**table** — a grid of cells. Optional `data` binds the single template row to an array, repeating it per item. A non-empty `header_columns` repeats on every page the table spans; a non-empty **`footer_columns`** row closes the table AND repeats just above every intra-table page break (the "carried forward" subtotal band — its cells interpolate against the root data, not row items). `options.stripe` (hex) zebra-stripes every second body row; a cell's own `fill` paints its background (over the stripe — totals, highlights); `colspan` merges a cell across column slots (summary rows); **`rowspan`** merges it down across rows — the slots it claims are skipped in the rows beneath, so those rows supply fewer cells, and the cell is drawn once at its own row tall enough to cover them all (use `valign` to centre it). `rowspan` applies to a table's literal `rows`; a data-bound table repeats one template row, so there is nothing to span.  `valign` (`top`/`middle`/`bottom`) positions a cell's content vertically in its row.

```json
{ "type": "table", "data": "items",
  "header_columns": [ { "text": "DESCRIPTION", "width": 280, "fontWeight": "bold",
                        "borderSides": { "bottom": "true" } } ],
  "rows": [ [ { "text": "${name}", "width": 280 },
              { "text": "${amount}", "width": 80, "alignment": "right" } ] ],
  "options": { "header": { "fillColor": "0F766E", "textColor": "FFFFFF" },
               "stripe": "f1f5f9", "padding_x": 6, "padding_y": 7 } }
```

A colspan totals row (3 columns, the label spans the first 2):

```json
{ "type": "table",
  "header_columns": [ { "text": "A", "width": 200 }, { "text": "B", "width": 100 }, { "text": "C", "width": 100 } ],
  "rows": [ [ { "text": "TOTAL DUE", "colspan": 2, "alignment": "right", "fontWeight": "bold" },
              { "text": "2,140.00 EUR", "alignment": "right", "fill": "fef3c7" } ] ] }
```

**hr** — a horizontal rule across the content width (or `width` pt). Advances the cursor.

```json
{ "type": "hr", "color": "cccccc", "thickness": 0.5, "width": 515 }
```

**rect** — a filled and/or stroked rectangle at the cursor (top-left). Useful for header bands and boxes. Does **not** advance the cursor — position it with `move`.

```json
{ "type": "rect", "width": 515, "height": 26, "fill": "f4f4f5", "border": "000000", "borderWidth": 0.5 }
```

**line** — a stroked segment from the cursor to `cursor + (dx, dy)`. Does not advance the cursor.

```json
{ "type": "line", "dx": 200, "dy": 0, "color": "cccccc", "width": 0.5 }
```

**ellipse** — a filled and/or stroked ellipse (circle when `rx == ry`) whose bounding-box top-left is the cursor. Does not advance the cursor.

```json
{ "type": "ellipse", "rx": 6, "ry": 6, "fill": "16a34a" }
```

`hr`, `line`, and `rect`/`ellipse` borders accept a **`dash`** array (pt on/off lengths, e.g. `[3, 2]`) for dashed/dotted strokes; `rect` accepts a **`radius`** (pt) for rounded corners.

**qr** — a QR code (square, side = `width` pt) rendered at the cursor. Does not advance the cursor. Either a SEPA "scan-to-pay" GiroCode or arbitrary text — see [Payment QR](#payment-qr-scan-to-pay).

```json
{ "type": "qr", "kind": "epc", "iban": "${payment.iban}", "name": "${payment.name}",
  "amount": "${payment.amount}", "currency": "${payment.currency}",
  "remittance": "${invoice.number}", "width": 110 }
```

**barcode** — a 1D barcode rasterised at the cursor, sized `width` × `height` pt. Does not advance the cursor. `value` is `${…}`-interpolated. `symbology` is one of `code128` (any printable ASCII), `ean13` (12 digits — the check digit is computed), `ean8` (7 digits), or `code39` (uppercase letters, digits, and `- . $ / + % space`). Set `humanReadable: true` to print the value as a caption below the bars. Invalid data (wrong length, unsupported characters) is **skipped with a warning**, not fatal.

```json
{ "type": "barcode", "symbology": "code128", "value": "ORDER-${order.id}",
  "width": 220, "height": 56, "humanReadable": true }
```

**list** — a bulleted or numbered list; flows like a paragraph and advances the cursor. `ordered` (default `false`) numbers the items (`1.`, `2.`, …) from `start` (default `1`); otherwise each item gets a bullet (`marker`, default `"•"`). Items are plain strings, or objects carrying a `text`/`spans` body and/or a nested `list` (rendered indented one level deeper). `indent` (pt) and `spacing` (pt between items) tune the layout, and `options` styles the item text (the same `fontSize`/`fontWeight`/`alignment` as a paragraph).

```json
{ "type": "list", "ordered": true, "options": { "fontSize": 11 }, "items": [
  "Grind the beans",
  "Boil water to 94°C",
  { "text": "Brew", "list": { "items": ["Bloom 30s", "Pour to 250 g"] } },
  { "spans": [ { "text": "Enjoy " }, { "text": "responsibly", "italic": true } ] }
] }
```

**chart** — a bar, line, pie, or donut chart drawn from the data. Occupies `width` × `height` pt at the cursor (plus an optional `title` above) and advances the cursor below it. `kind` is `bar`, `line`, `pie`, or `donut` (a pie with a ring cutout — whatever is behind the chart shows through the hole). Points come either from a **data binding** — `data` names an array in the data document and `label`/`value` name the fields read from each item — or from inline `points`. `colors` (hex, no `#`) are cycled across points; a built-in palette is used when omitted. For `pie`/`donut`, `legend` adds a swatch + percentage list; for `bar`/`line`, `axis` draws axis lines and category labels, and `gridlines: true` adds horizontal value-axis gridlines with tick labels.

**Multiple series.** Instead of a single `value`, give `values` — an array of `{ field, name?, color? }`. `data`/`label` still name the array and the category field, and each series reads its own `field` from every item. Bars render **grouped** side-by-side (or **stacked** with `mode: "stacked"`); `line` draws one line per series; both show a legend of the series `name`s.

```json
{ "type": "chart", "kind": "bar", "data": "quarters", "label": "q", "gridlines": true,
  "values": [ { "field": "fy24", "name": "FY 2024", "color": "94a3b8" },
              { "field": "fy25", "name": "FY 2025", "color": "0f766e" } ],
  "width": 460, "height": 160 }
```

```json
{ "type": "chart", "kind": "bar", "title": "Revenue by month",
  "data": "months", "label": "name", "value": "revenue", "width": 360, "height": 160 }

{ "type": "chart", "kind": "pie", "width": 360, "height": 160, "points": [
  { "label": "Rent", "value": 1200 }, { "label": "Payroll", "value": 3400 },
  { "label": "Cloud", "value": 800 } ] }
```

### Control flow: repeat, if / unless

Two structural elements make the whole document data-driven, not just table rows:

**repeat** — lay out `content` (an array of elements) once per item of the `data` array, with `${field}` scoped to each item (falling back to the root) — the block-level analogue of a data-bound table row. A missing or empty array renders nothing. Repeats **nest**: an inner `repeat` (or a data-bound `table`/`chart`) resolves its `data` path against the **current item** first and the document root second, so an outer repeat over `sections` can contain one over that section's own `lines` — which is how grouped line items with per-group subtotals are built.

```json
{ "type": "repeat", "data": "invoices", "content": [
  { "type": "paragraph", "spans": [ { "text": "${number}", "fontWeight": "bold" }, { "text": " — ${customer}" } ] },
  { "type": "hr" }
] }
```

**if** / **unless** — render `content` only when a condition holds (`if`) or fails (`unless`); an optional `else` array is the other branch. The condition reads `${when}`: with `equals` it's a string-equality test, otherwise a truthiness test (a value is falsy when it is missing, empty, `false`, `0`, or `null`).

```json
{ "type": "if", "when": "paid", "equals": "true",
  "content": [ { "type": "paragraph", "value": "PAID IN FULL" } ],
  "else":    [ { "type": "paragraph", "value": "Balance due" } ] }

{ "type": "unless", "when": "items",
  "content": [ { "type": "paragraph", "value": "No line items." } ] }
```

> A `table` or `chart` nested inside a `repeat` still binds its own `data` key against the **top-level** data document, not the current item.

### Cells: text & rich

A cell is a simple **text** cell, or a **rich** cell whose `content` stacks multiple items — text lines *and* images — in one cell.

```json
{ "content": [
    { "type": "text",  "value": "${company.name}", "fontSize": 12, "fontWeight": "bold" },
    { "type": "text",  "value": "${company.city}", "fontSize": 10 },
    { "type": "image", "value": "file://logo.png", "width": 80 }
  ],
  "width": 200, "alignment": "left",
  "borderSides": { "right": "false", "left": "false", "top": "false", "bottom": "false" } }
```

### Styling & colours

- `alignment` — `left` / `right` / `center` / `justify` (case-insensitive; `justify` works on plain-`value` and `spans` paragraphs, and leaves the last line left-aligned).
- `fontSize` (pt), `fontWeight` — `normal` / `bold`.
- `link` — an external URL (on a paragraph's `options` or a text cell's style). The text becomes a clickable, borderless link annotation; the Factur-X output stays PDF/A-3b conformant (the Print flag is set automatically). Example: `{ "type": "paragraph", "value": "Pay online", "options": { "link": "https://pay.example/42" } }`.
- `bookmark` / `anchor` / `linkTo` (paragraph `options`) — navigation. `bookmark` adds a PDF outline (sidebar) entry; **`bookmarkLevel`** nests it (1 = top; a level-2 entry nests under the last level-1, like headings); `anchor` names a jump target; `linkTo` makes the text a clickable internal jump to an `anchor`. Great for multi-page statements / a clickable table of contents. (`linkTo` also accepts `link_to`.)
- `width` — column width (pt). Width-less columns split the remainder; over-wide rows scale to fit.
- `borderSides` — `{ "top": "true", "bottom": "false", ... }`; strings or bools. When present, omitted sides default to `true`; when absent entirely, no borders.
- `borderColor` — hex without `#`, 3 or 6 digits (`"fff"`, `"EEEEEE"`). Default light grey.
- `fill` (cell) — background fill for one cell (hex). Painted over the zebra stripe and the header band, beneath borders and text.
- `valign` (cell) — vertical alignment within the row: `top` / `middle` (default, optically centered) / `bottom`.
- `colspan` (cell) — merge the cell across that many column slots; following cells shift right. Define column widths with `header_columns` (or a spanless row) and use `colspan` in body/summary rows.
- `options.stripe` (table) — zebra fill (hex) behind every second body row. Header rows are never striped.
- `header.fillColor` / `textColor` / `borderColor` — the header row's band fill, text colour, and border. Body text is always black; accents come from bands, stripes, and rules.

### Interpolation

- `${a.b.c}` — dotted path into the data; missing paths render empty (with a warning).
- `$${...}` — a **literal** `${...}` (double the `$`): the token is printed verbatim instead of interpolated. Use it to show template syntax in the output itself (a code sample, documentation) or wherever a `$` legitimately precedes a `{`. Works in both `value` and `spans` text.
- Inside a data-bound table, `${field}` resolves against the row item first, then the root.
- `#PAGE#` / `#PAGES#` (alias `#TOTAL_PAGE#`) — page tokens, substituted after pagination. They work in **footer, header, and body** paragraphs (`value` form; a `spans` paragraph renders them literally).
- `#PAGE_OF:anchor#` — the 1-based page number of the paragraph carrying `"anchor": "…"`. Combine with `linkTo` for a **table of contents with real page numbers**: `{ "value": "Charts ..... p. #PAGE_OF:sec-charts#", "options": { "linkTo": "sec-charts" } }`. An unknown anchor renders empty with a warning.
- Token lines defer to a second pass, so their link annotations cover the full line box and underline/strike are skipped (the substituted width isn't known yet).

### Inline rich text

A `paragraph` may carry `spans` instead of `value` to mix weight, size, color, and inline links **within one wrapped flow**. Each span inherits the paragraph `options` for fields it omits; lines wrap together and the line height follows the largest span on each line.

```json
{ "type": "paragraph", "options": { "fontSize": 12 }, "spans": [
  { "text": "Amount due: " },
  { "text": "EUR 600.00", "fontWeight": "bold", "color": "0F766E", "fontSize": 16 },
  { "text": "  —  " },
  { "text": "pay now", "link": "https://pay.example/42", "color": "2563eb" },
  { "text": " (", "italic": true }, { "text": "see README", "mono": true }, { "text": ")", "italic": true }
] }
```

Span fields: `text` (required), `fontSize`, `fontWeight`, `italic` (bool), `mono` (bool — monospace, e.g. for `code`), `color` (hex), `link` (external URL), `underline` / `strike` (bool — the stroke follows the span's color, so a red `strike` span reads as a redlined price). `italic` and `mono` need the matching faces in the font dir (Titillium italics + JetBrains Mono ship by default); if a face is missing the span degrades to the nearest available one.

**A formula in the line.** A span may carry a picture instead of `text`: `svg` (an SVG document) with its `width`, its `height` above the baseline and its `depth` below it, in pt, and an `alt` text for tagged PDFs. It sits on the line's baseline, never breaks, stays vector, and the line grows when it stands taller or deeper than the text. `eui_math(src, opts)` answers exactly those four fields for a LaTeX formula (an EUI app's catalogue also has `math_svg`); give it the paragraph's `fontSize` as `size`:

```soli
f = eui_math("x^2 + \\frac{1}{2}", {"size": 12})
spans = [
  {"text": "so "},
  {"svg": f["svg"], "width": f["width"], "height": f["height"], "depth": f["depth"], "alt": "x squared plus one half"},
  {"text": " holds."}
]
```

A span without a `width` and `height` is skipped with a warning. For a formula on its own line, put it in a `spans` paragraph alone, or use an `image` with the SVG as a `data:` URI.

**From markdown.** [`Markdown.to_spans(md)`](markdown) parses inline markdown — `**bold**`, `*italic*`, `` `code` `` (→ mono), `[text](url)` — into exactly this spans array, so you can author rich text as markdown:

```soli
let spans = Markdown.to_spans("Pay **now**, read the `README`, see [docs](https://x).")
let template = { "fonts": ["titillium"],
  "content": [ { "type": "paragraph", "spans": spans } ] }
let pdf = PDF.render(template.to_json(), "{}")
```

### Payment QR (scan-to-pay)

**How it works.** An EPC QR encodes a **SEPA bank transfer** — not a card charge or a payment link. The customer opens their **banking app**, scans the code, and the transfer is **pre-filled** (payee name, IBAN, BIC, amount, reference); they just confirm. It's a *push* payment the payer approves in their own bank, so nothing is charged automatically and there's no real-time callback — you reconcile incoming transfers by the **remittance reference** (your invoice/receipt number). It's **EUR / SEPA only**, recognized by SEPA-area banking apps (ubiquitous as the "GiroCode" in the DACH region); apps outside SEPA generally won't read it. The code is built and rasterized into the PDF locally — no network call.

Under the hood it's a fixed EPC069-12 text block (not a URL): a `BCD` service tag + version, `SCT` (SEPA Credit Transfer), then BIC, beneficiary name, IBAN, `EUR<amount>` (leave the amount empty to let the payer enter it), and your reference. The whole payload must stay ≤ 331 bytes and uses error-correction level **M**, as EPC mandates.

A `qr` element renders a QR code as a raster image (square, side = `width` pt). Two kinds:

- **`"kind": "epc"`** (default) — an **EPC069-12 "GiroCode"** SEPA Credit Transfer. The buyer scans it in their banking app and the payee/IBAN/amount/reference are pre-filled. All string fields are `${…}`-interpolated.

  | field | notes |
  |---|---|
  | `name` | Beneficiary (seller) name. Required. ≤ 70 chars. |
  | `iban` | Beneficiary IBAN. Required. ≤ 34 chars. |
  | `bic` | Optional within the EEA. |
  | `amount` | Decimal; re-formatted to 2 dp. Must be **EUR** and within `0.01…999999999.99`. |
  | `currency` | Must be `EUR` (EPC is EUR-only); defaults to `EUR`. |
  | `remittance` | Unstructured reference (e.g. the invoice number). ≤ 140 chars. |
  | `purpose` | Optional 4-char purpose code. |

  Invalid input (non-EUR, missing IBAN, over-long fields) is **skipped with a warning**, not fatal.

- **`"kind": "text"`** — encodes `value` verbatim.

When you use `PDF.facturx_from_invoice`, a ready-made `payment` block is exposed in the render data so the QR binds straight to the invoice — give the seller an `iban` (and optional `bic`):

```json
{ "type": "qr", "kind": "epc",
  "name": "${payment.name}", "iban": "${payment.iban}", "bic": "${payment.bic}",
  "amount": "${payment.amount}", "currency": "${payment.currency}",
  "remittance": "${payment.remittance}", "width": 110 }
```

`payment.amount` is the amount due with **no currency symbol** (e.g. `600.00`), `payment.currency` the ISO code, and `payment.remittance` the invoice number.

### Fonts

No fonts are embedded in the `soli` binary. Put font files in a `font/` folder (default `font_dirs`). On [Cloudflare Workers](../edge.md#pdf), where there is no folder to read, the runtime falls back to four Titillium Web faces compiled into it. The template's `fonts` field names the primary family; its Regular/Bold are resolved from the files, and any other loaded font becomes a fallback (e.g. a CJK font). Uncovered characters are dropped with a warning.

```
font/
  TitilliumWeb-Regular.ttf
  TitilliumWeb-Bold.ttf
  NotoSansJP-Regular.ttf   # optional CJK fallback
```

---

## Factur-X & PDF/A-3b

The `profile` sets the embedded file's `/AFRelationship` and XMP `fx:ConformanceLevel`; match it to your XML's BT-24 guideline id.

| profile | Contents | AFRelationship |
|---|---|---|
| `minimum` | Parties + totals | Data |
| `basicwl` | Header + totals, no lines | Data |
| `basic` | Line items (subset) | Alternative |
| `en16931` | Full EN 16931 (default) | Alternative |
| `extended` | EN 16931 + extras | Alternative |

Validate:

```bash
verapdf -f 3b invoice.pdf            # PDF/A-3b → PASS (146/146 rules)
java -jar Mustang-CLI.jar --action validate --source invoice.pdf
```

### Typed invoice document

`PDF.facturx_from_invoice` takes a typed invoice instead of separate data + XML. Totals and the VAT breakdown are computed from the lines, then mapped onto the template (`invoice.*`, `company.*` = seller, `customer.*` = buyer, `items[]`, `total.*`, `infos.text`) and emitted as CII XML.

```json
{
  "number": "#12345",
  "issue_date": "2025-11-28",
  "due_date": "2025-12-28",
  "currency": "EUR",
  "note": "Thank you for your business.",
  "seller": {
    "name": "PDFx", "address_line": "1 Rue des Champs-Élysées",
    "postcode": "75000", "city": "PARIS",
    "country": "FR", "country_name": "France",
    "phone": "+33 6 12 34 80 32", "vat_id": "FRXX999999999",
    "legal_id": "512 345 679 00017"
  },
  "buyer": {
    "name": "John Doe", "address_line": "123 Main St",
    "postcode": "12345", "city": "NYC", "country": "US", "country_name": "USA"
  },
  "lines": [
    { "name": "Item 1", "quantity": 1, "unit_price": 100, "vat_rate": 20.0 },
    { "name": "Item 2", "quantity": 2, "unit_price": 200, "vat_rate": 20.0 }
  ],
  "allowances": [
    { "reason": "Volume discount", "percent": 10, "vat_rate": 20.0 }
  ],
  "charges": [
    { "reason": "Shipping", "amount": "20.00", "vat_rate": 20.0 }
  ],
  "payment_terms": "30 days net"
}
```

| Field | Notes |
|---|---|
| `number`, `issue_date`, `currency` | Required. `issue_date` is `YYYY-MM-DD`. |
| `due_date`, `note`, `type_code` | Optional. `type_code` defaults to `380` (commercial invoice); accepted codes: `380`, `381` (credit note), `384`, `389`, `261`, `386`. |
| `currency_symbol` | Optional; otherwise derived from the code (`EUR`→`€`, `USD`→`$`, …). |
| `prepaid` | Optional amount already paid; subtracted to give the amount due and emitted as `TotalPrepaidAmount` (BT-113). |
| `allowances[]` | Optional document-level discounts (BG-20): `reason` + **exactly one** of `amount` / `percent` (of the line-net total), plus `vat_rate`/`vat_category` (default `S`). Reduce the tax basis of their VAT group. |
| `charges[]` | Optional document-level charges — shipping, fees (BG-21). Same shape as `allowances`; they increase the tax basis. A charge/allowance with a rate no line uses gets its own VAT-breakdown row. |
| `payment_terms` | Optional free-text payment terms (BT-20), e.g. `"30 days net"`. Emitted with `due_date` in the CII `SpecifiedTradePaymentTerms` block. |
| `seller` / `buyer` | `name`, `address_line`, `postcode`, `city`, `country` (ISO-2), `country_name`, `phone`, `vat_id`. The seller's `vat_id` is required by EN 16931 when VAT is charged. |
| `seller.legal_id` / `buyer.legal_id` | Optional legal registration identifier — **SIREN** or **SIRET** in France (BT-30 / BT-47). See [SIREN, SIRET and the French mandate](#siren-siret-and-the-french-mandate). |
| `seller.iban` / `seller.bic` | Optional. When present, exposed as the `payment.*` render-data block for an EPC [scan-to-pay QR](#payment-qr-scan-to-pay). |
| `lines[]` | `name`, `unit_price`, `quantity` (default `1`), `vat_rate` (percent), `unit_code` (default `C62`), `vat_category` (default `S`). |

Amounts accept a number (`100`, `100.5`) or a numeric string (`"100.50"`) and are kept exact to the cent.

**Credit notes.** Set `"type_code": "381"` (or `261` for self-billed): amounts stay **positive** — in CII the type code carries the semantics, there is no separate credit-note document. The render data exposes `invoice.type_code` and a ready-made `invoice.type_label` (`"Invoice"` / `"Credit note"`) for the template's title line.

**Render-data paths.** Besides `items[]`, the computed figures land on `total.*`: `total.amount` (line total), `total.discount` (BT-107), `total.charges` (BT-108), `total.taxable` (the tax basis, BT-109 — differs from `total.amount` once allowances/charges exist), `total.vat`, `total.due_amount`. Each allowance/charge is also exposed for display in `discounts[]` / `charges[]` as `{ reason, amount, percent }` — bind them with a `repeat` or a data-bound `table` for the totals card:

```json
{ "type": "repeat", "data": "discounts", "content": [
  { "type": "paragraph", "value": "${reason}  −${amount}", "options": { "alignment": "right" } }
] }
```

### SIREN, SIRET and the French mandate

`legal_id` fills the legal registration identifier — BT-30 for the seller, BT-47 for the buyer:

```json
"seller": { "legal_id": "512 345 679 00017" },
"buyer":  { "legal_id": "842917361" }
```

which emits, in the CII party block:

```xml
<ram:SellerTradeParty>
  <ram:Name>Meridian Instruments SAS</ram:Name>
  <ram:SpecifiedLegalOrganization>
    <ram:ID schemeID="0009">51234567900017</ram:ID>
  </ram:SpecifiedLegalOrganization>
  ...
```

**The scheme is inferred.** A 9-digit value is a SIREN and gets `schemeID="0002"` (SIRENE); a 14-digit value is a SIRET and gets `schemeID="0009"`. Spaces are stripped, so the readable `"512 345 679 00017"` travels as the 14 bare digits a routing directory expects. Set `legal_id_scheme` explicitly for any other [ISO 6523 ICD](https://www.iso.org/standard/47435.html) code:

```json
"seller": { "legal_id": "34567890", "legal_id_scheme": "0106" }
```

A non-numeric value with no explicit scheme — a Dutch `"KvK 34567890"`, say — is emitted as a bare `<ram:ID>` with no `schemeID` rather than being tagged with a wrong one. EN 16931 allows that.

**Is it mandatory?** Not in the standard: `BR-CO-26` only requires *one* of BT-30, BT-31 (VAT id) or BT-32 on the seller, so a VAT number alone validates. It is mandatory **in France** — the SIREN is already a statutory invoice mention, the reform adds the buyer's SIREN for domestic B2B, and routing keys off the SIRET. Fill it for any invoice that has to travel in France.

Both identifiers also reach the template as `company.registration` / `customer.registration` (and `company.vat_number` / `customer.vat_number`), so the visual PDF can print the statutory mentions the XML carries. The `invoice_compliant` sample does exactly this — [open it in the playground](/docs/builtins/pdf-playground?sample=invoice_compliant).

---

## From Ruby (`soli-pdf` gem)

Not on Soli? The `soli-pdf` gem wraps the standalone `render_pdf` binary, so any Ruby app can turn a JSON template + JSON data into a PDF. It is not on RubyGems: add it to your `Gemfile` from the Soli repository, then `bundle install`:

```ruby
gem "soli-pdf", git: "https://github.com/solisoft/soli_lang", glob: "gem/soli-pdf/*.gemspec"
```

```ruby
require "soli/pdf"

pdf = Soli::PDF.render(template: template_hash, data: { "invoice" => { "number" => "F-42" } })
File.binwrite("invoice.pdf", pdf)
```

Options: `title`, `author`, `subject`, `password`, `owner_password`, `stationery:`, `attachments:`, `fonts:`, `image_dirs:`, `images: false`, and `xml:` / `invoice:` for Factur-X. A failed render raises `Soli::PDF::RenderError` with the renderer's message. On first use the gem downloads `render-pdf-<os>-<arch>.tar.gz` from the Soli release (the binary plus the bundled fonts), verifies its SHA-256 and caches it under `~/.cache/soli-pdf/`; set `SOLI_PDF_BIN` to use your own build.

The binary itself reads JSON from stdin and writes the PDF to stdout: `render_pdf --template t.json --data - -o - < data.json > out.pdf` (`-` may stand for one input only).

**Image sources.** `data:` URIs always load. A local path (`file://…` or bare) is read only if it resolves, symlinks included, inside the working directory or a directory passed with `--image-dir` (repeatable); anything else is skipped with a warning, so a template carrying user data cannot embed `/etc/passwd`. An `http(s)` URL is fetched only if its host resolves to public addresses — loopback, private, link-local and similar ranges are refused, the connection is pinned to the checked address and each redirect is re-checked — and never with `--no-images`. From the gem, local images resolve against your process's working directory (the app root under Rails).

## From Python (`soli-pdf` package)

The `soli-pdf` Python package does the same for Python 3.9+, with no dependency beyond the standard library. It is not on PyPI: install it from the Soli repository.

```bash
pip install "soli-pdf @ git+https://github.com/solisoft/soli_lang#subdirectory=python/soli-pdf"
```

```python
import soli_pdf

pdf = soli_pdf.render(template=template_dict, data={"invoice": {"number": "F-42"}})
open("invoice.pdf", "wb").write(pdf)

rendered = soli_pdf.render_with_warnings(template=template_dict, data=data)
rendered.pdf, rendered.warnings
```

It takes the gem's options as keyword arguments (`title`, `author`, `subject`, `password`, `owner_password`, `stationery`, `attachments`, `fonts`, `image_dirs`, `images=False`, `xml` / `invoice`), plus `timeout`. `template`, `data` and `invoice` take a dict, a list or JSON text, and `Decimal` and `date` values travel as strings. A failed render raises `soli_pdf.RenderError`. On first use the package downloads `render_pdf` from the Soli release, verifies its SHA-256 and caches it under `~/.cache/soli-pdf/`; set `SOLI_PDF_BIN` to use your own build. Local images resolve against the process's working directory.

---

## Performance

Generation is in-process and CPU-bound. Benchmark a controller that renders an invoice on every request with [oha](https://github.com/hatoo/oha):

```soli
def pdf_bench
  let pdf = PDF.render(slurp("pdf/template.json"), slurp("pdf/data.json"),
                       { "fetch_images": false })
  return { "status": 200, "headers": {"Content-Type": "text/plain"},
           "body": "generated " + len(pdf) + " base64 bytes" }
end
```

```bash
oha -n 3000 -c 50 http://127.0.0.1:8080/pdf-bench
```

A Latin-only invoice renders in a couple of milliseconds (~135 KB). Framework overhead is negligible (`/health` sustains tens of thousands of req/s) — the cost is the PDF. Each font is reduced to the glyphs the document uses. Its glyph tables keep their full size, though, so a document that uses a CJK fallback font stays large and slower: about 6 MB and 145 ms for the sample invoice.
