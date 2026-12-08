# EUI view builders, part 7: music notation.
#
#   score("\\relative c' { \\time 3/4 c4( d e) | g2. \\bar \"|.\" }",
#         {"width": 640})
#
# A score is engraved on the server by eui-score, eui's engraver, which
# Soli runs as a WebAssembly module (`eui_score_layout`, `eui_score_bands`,
# `eui_score_midi`, `eui_score_pdf`, `eui_score_parse`; the app's own when
# `soli.toml` names one in `[eui] score_wasm`). It is drawn as a column of
# canvases, a band each: staff lines, stems and bar lines as rectangles,
# and every curved thing — a notehead, a clef, a beam, a slur — as a fill
# (03 §1.1, kind 5) cut from the outlines of Emmentaler, LilyPond's own
# music font. No font travels and no text node is involved.
#
# The input is LilyPond's own language, as much of it as eui-score reads.
# Anything else is refused with its position — a score that silently lost
# a note would look almost right, which is the costly way to be wrong
# (03 §4).
#
# This file engraved in Soli too, for a server without the native
# engraver; it no longer does, and a server without it is told so. What
# stays is what a view needs around the engraver: the builder, A4 sheets,
# SVG for a page or a PDF, and the few helpers the score editor draws its
# toolbar and reads its model with.
#
# Every length below is in staff spaces, y down, the top staff line at 0
# and the bottom one at 4. A staff position counts half spaces up from the
# middle line, as LilyPond's does: the top line is 4, the bottom one -4.

const SCORE_MEMO = {}

# General MIDI's instruments by LilyPond's names for them (`midiInstrument`),
# from its `instrument-names-alist`.
const SCORE_MIDI_PROGRAMS = {"acoustic grand": 0, "bright acoustic": 1, "electric grand": 2, "honky-tonk": 3, "electric piano 1": 4, "electric piano 2": 5, "harpsichord": 6, "clav": 7, "celesta": 8, "glockenspiel": 9, "music box": 10, "vibraphone": 11, "marimba": 12, "xylophone": 13, "tubular bells": 14, "dulcimer": 15, "drawbar organ": 16, "percussive organ": 17, "rock organ": 18, "church organ": 19, "reed organ": 20, "accordion": 21, "harmonica": 22, "concertina": 23, "acoustic guitar (nylon)": 24, "acoustic guitar (steel)": 25, "electric guitar (jazz)": 26, "electric guitar (clean)": 27, "electric guitar (muted)": 28, "overdriven guitar": 29, "distorted guitar": 30, "guitar harmonics": 31, "acoustic bass": 32, "electric bass (finger)": 33, "electric bass (pick)": 34, "fretless bass": 35, "slap bass 1": 36, "slap bass 2": 37, "synth bass 1": 38, "synth bass 2": 39, "violin": 40, "viola": 41, "cello": 42, "contrabass": 43, "tremolo strings": 44, "pizzicato strings": 45, "orchestral harp": 46, "timpani": 47, "string ensemble 1": 48, "string ensemble 2": 49, "synthstrings 1": 50, "synthstrings 2": 51, "choir aahs": 52, "voice oohs": 53, "synth voice": 54, "orchestra hit": 55, "trumpet": 56, "trombone": 57, "tuba": 58, "muted trumpet": 59, "french horn": 60, "brass section": 61, "synthbrass 1": 62, "synthbrass 2": 63, "soprano sax": 64, "alto sax": 65, "tenor sax": 66, "baritone sax": 67, "oboe": 68, "english horn": 69, "bassoon": 70, "clarinet": 71, "piccolo": 72, "flute": 73, "recorder": 74, "pan flute": 75, "blown bottle": 76, "shakuhachi": 77, "whistle": 78, "ocarina": 79, "lead 1 (square)": 80, "lead 2 (sawtooth)": 81, "lead 3 (calliope)": 82, "lead 4 (chiff)": 83, "lead 5 (charang)": 84, "lead 6 (voice)": 85, "lead 7 (fifths)": 86, "lead 8 (bass+lead)": 87, "pad 1 (new age)": 88, "pad 2 (warm)": 89, "pad 3 (polysynth)": 90, "pad 4 (choir)": 91, "pad 5 (bowed)": 92, "pad 6 (metallic)": 93, "pad 7 (halo)": 94, "pad 8 (sweep)": 95, "fx 1 (rain)": 96, "fx 2 (soundtrack)": 97, "fx 3 (crystal)": 98, "fx 4 (atmosphere)": 99, "fx 5 (brightness)": 100, "fx 6 (goblins)": 101, "fx 7 (echoes)": 102, "fx 8 (sci-fi)": 103, "sitar": 104, "banjo": 105, "shamisen": 106, "koto": 107, "kalimba": 108, "bagpipe": 109, "fiddle": 110, "shanai": 111, "tinkle bell": 112, "agogo": 113, "steel drums": 114, "woodblock": 115, "taiko drum": 116, "melodic tom": 117, "synth drum": 118, "reverse cymbal": 119, "guitar fret noise": 120, "breath noise": 121, "seashore": 122, "bird tweet": 123, "telephone ring": 124, "helicopter": 125, "applause": 126, "gunshot": 127}

# ---- The builder -----------------------------------------------------------

# `opts`: "width" (px, default 600), "staff_space" (px, default 8),
# "colour" (a role, default "text.default"), "marks" — a hash from an
# item's number (its place among the notes and rests, from 0, as a string)
# to the role it is drawn in instead: how an editor shows what is selected —
# and "page": "a4", which lays the music out on A4 sheets at LilyPond's
# staff size and answers a column of pages `width` px wide.
def score(src, opts)
  width = opts["width"] ?? 600
  if opts["page"] == "a4"
    sheets = score_pages(src, opts)["pages"]
    return column({"gap": 6, "width": width}, sheets.map { |sheet| score_sheet(sheet, width) })
  end
  sp = opts["staff_space"] ?? 8
  engraved = score_layout(src, float(width) / sp, {})
  score_band_column(engraved, sp, opts, width, int(Math.ceil(engraved["height"] * sp)))
end

# A4 at LilyPond's default staff size, 20 pt — a staff space of 5 pt, 1.764
# mm — and its default margins: 10 mm at the sides, 5 at the top, the
# first system indented 15. In staff spaces. The bottom one is 12, not
# LilyPond's 6: the PDF's footer sits on the 6 mm line (`foot`, up from the
# paper's edge), and the music stops above it.
def score_a4()
  space = 25.4 * 5.0 / 72.0
  {"w": 210.0 / space, "h": 297.0 / space, "left": 10.0 / space, "right": 10.0 / space, "top": 5.0 / space, "bottom": 12.0 / space, "indent": 15.0 / space, "foot": 6.0 / space}
end

# The music on its paper, as `score_pdf` prints it: the engraving, the px
# per staff space that makes a sheet `width` px wide, and one canvas a page.
# `"fit"` lays it out as the PDF does — on the paper its source asks for, a
# little smaller when that saves a page — and answers that `sheet`; an
# engraver before it reads the A4 numbers beside it instead (lang #1267).
def score_pages(src, opts)
  a4 = score_a4()
  width = opts["width"] ?? 600
  line_w = a4["w"] - a4["left"] - a4["right"]
  engraved = score_layout(src, line_w, {"fit": true, "page_h": a4["h"], "top": a4["top"], "bottom": a4["bottom"], "left": a4["left"], "indent": a4["indent"], "gap": 12.0})
  paper = engraved["sheet"] ?? a4
  sp = float(width) / paper["w"]
  height = int(paper["h"] * sp)
  sheets = engraved["pages"].map { |pg| score_band_column(engraved, sp, opts.merge({"page_index": pg["index"]}), width, height) }
  {"engraved": engraved, "sp": sp, "pages": sheets, "height": height}
end

# A sheet of paper: the page's own canvas on the raised surface, a shadow
# under it, so a screen shows where each page ends.
def score_sheet(sheet, width)
  {"k": "box", "s": {"bg": "surface.raised", "shadow": 2, "width": width, "border": 1, "border_color": "border.subtle"}, "c": [sheet]}
end

# The engraving a view draws: what eui-score answers for the source at
# `width_ss` staff spaces — the systems, their pages and tops, and each
# bar's items with their numbers and x. The engraving itself stays in the
# engraver, keyed by its source and layout; `score_band_column` draws it.
# `layout`: `page_h` (absent: one endless page, a screen), the margins
# `top`, `bottom` and `left`, the first system's `indent`, and `gap`, the
# distance from one staff to the next. A refusal comes back as
# `{"error": message}` and is thrown here.
def score_layout(src, width_ss, layout)
  score_native("eui_score_layout")
  laid = eui_score_layout(src, width_ss, layout)
  throw laid["error"] unless laid["error"].nil?

  laid
end

# What the source says, for an editor that reads it back into its model:
# `{header, staves, groups, events}`, each staff its `events`, `props` and
# `lyrics`, `events` the first staff's. An event is `{k, at}` and what its
# kind carries: a note's or a rest's `pitches` (`d`, c' being 7, and
# `alter`), `base`, `dots`, `tie`, `slur_on`, `slur_off`, `count`, and when
# it has them `voice`, `spacer`, `dyn`, `hairpin`, `hairpin_end`,
# `scripts`, `texts`, `tuplet`; a clef's `v`, a key's `fifths`, a time's
# `n` and `d`, a bar line's `v`, a tempo's `text`, `base` and `bpm`, a
# break's `page`. Throws what the engraver refuses, as `score_layout` does.
def score_parse(src)
  score_native("eui_score_parse")
  read = eui_score_parse(src)
  throw read["error"] unless read["error"].nil?

  read
end

# A formula (spec 03 §1.5), in the subset of LaTeX the engraver module's math
# engine reads: `\frac{a}{b}`, `x^2_i`, `\sqrt[3]{x}`, `\sum_{k=0}^n`,
# `\left( … \right)`, `\begin{pmatrix} … \end{pmatrix}`, `\text{…}`. A
# `math` node: a client of protocol 12 typesets it, and an older one is sent
# the same paths as a canvas by the server. `opts`: `display` (a block, with
# limits above and below a sum), `size` (the em in px; absent, the node's
# font size, 16 for an older client), `colour`. A source outside the subset
# is thrown here, before it is sent: "math: unknown command \foo (at
# character 12)".
def math(src, opts = {})
  math_set(src, opts)
  props = {"src": src, "display": opts["display"] ?? false}
  props["size"] = opts["size"] unless opts["size"].nil?
  props["colour"] = opts["colour"] unless opts["colour"].nil?
  {"k": "math", "p": props}
end

# The same formula as SVG, for a PDF: `{svg, width, height, depth}` in pt at
# `opts["size"]` (12), the baseline `height` from its top, so a template sets
# it on the baseline of its paragraph or as a block. The PDF stays vector.
def math_svg(src, opts = {})
  set = math_set(src, opts.merge({"size": opts["size"] ?? 12}))
  {"svg": set["svg"], "width": set["width"], "height": set["height"], "depth": set["depth"]}
end

def math_set(src, opts)
  score_native("eui_math")
  set = eui_math(src, {"display": opts["display"] ?? false, "size": opts["size"] ?? 16, "colour": opts["colour"] ?? "text.default"})
  throw set["error"] unless set["error"].nil?

  set
end

# Throws, unless this server has the native door `name`.
def score_native(name)
  throw "score: this server has no #{name}: it takes a Soli that runs eui-score" unless defined(name)
end

# A small cache per worker, by kind: the last `size` answers, the oldest
# dropped first.
def score_memo_get(kind, key)
  store = SCORE_MEMO[kind]
  return nil if store.nil?

  store["v"][key]
end

def score_memo_put(kind, key, value, size)
  SCORE_MEMO[kind] = {"v": {}, "order": []} unless SCORE_MEMO.has_key(kind)
  store = SCORE_MEMO[kind]
  unless store["v"].has_key(key)
    store["order"].push(key)
    if store["order"].length > size
      gone = store["order"][0]
      store["order"] = range(1, store["order"].length).map { |k| store["order"][k] }
      store["v"].delete(gone)
    end
  end
  store["v"][key] = value
  value
end

# ---- What the editor reads and draws with ----------------------------------

# The ticks in a whole note. 256 × 105: a 1/32 with three dots is still a
# whole number of ticks, and so is any of them in a triplet, a quintuplet,
# a sextuplet or a septuplet.
def score_whole()
  26880
end

def score_glyphs()
  SCORE_MEMO["glyphs"] = smufl_glyph_table() unless SCORE_MEMO.has_key("glyphs")
  SCORE_MEMO["glyphs"]
end

def score_glyph(name)
  score_glyphs()[name]
end

def score_max(u, v)
  u > v ? u : v
end

def score_min(u, v)
  u < v ? u : v
end

# A modulo that is never negative: Soli's `%` keeps the dividend's sign.
def score_mod(u, m)
  (u % m + m) % m
end

# The middle line's diatonic number under each clef: a staff position is the
# distance from it.
def score_clef_mid(clef)
  {"treble": 13, "bass": 1, "alto": 7}[clef]
end

# The alteration a key gives each step, c = 0 … b = 6.
def score_key_alters(fifths)
  out = [0, 0, 0, 0, 0, 0, 0]
  sharps = [3, 0, 4, 1, 5, 2, 6]
  flats = [6, 2, 5, 1, 4, 0, 3]
  for k in range(0, score_max(fifths, -fifths))
    if fifths > 0
      out[sharps[k]] = 1
    else
      out[flats[k]] = -1
    end
  end
  out
end

def score_head_name(base)
  return "noteheadWhole" if base == 1
  return "noteheadHalf" if base == 2

  "noteheadBlack"
end

def score_flag_name(base, up)
  stem = {"8": "8th", "16": "16th", "32": "32nd"}[str(base)]
  "flag#{stem}#{up ? "Up" : "Down"}"
end

def score_dyn_letters(dyn)
  names = {"p": "dynamicPiano", "m": "dynamicMezzo", "f": "dynamicForte", "r": "dynamicRinforzando", "s": "dynamicSforzando", "z": "dynamicZ", "n": "dynamicNiente"}
  dyn.chars().map { |ch| names[ch] }
end

def score_r(v)
  float(v).round(2)
end

# A rectangle at least a px each way: a staff line or a stem drawn small —
# a page of A4 on a screen — must not round away to nothing.
def score_rect(ink, x, y, w, ht, sp)
  [1, ink, score_r(x * sp), score_r(y * sp), score_r(score_max(w * sp, 1.0)), score_r(score_max(ht * sp, 1.0)), 0]
end

# A fill in staff spaces, `[cmd, args…]`, moved by (ox, oy) and scaled.
def score_fill(ink, cmds, ox, oy, sp)
  out = [5, ink]
  i = 0
  n = cmds.length
  while i < n
    c = cmds[i]
    out.push(c)
    args = [2, 2, 4, 6, 0][c]
    for jj in range(0, args)
      v = cmds[i + 1 + jj]
      out.push(score_r((jj % 2 == 0 ? ox + v : oy + v) * sp))
    end
    i += 1 + args
  end
  out
end

# ---- Files -----------------------------------------------------------------

# The same source as a Standard MIDI File, as LilyPond's `\\midi` writes
# it: what is written, played once. `opts`: "bpm" and "beat" (the note
# value a beat is) for a source with no `\\tempo`; "program", the General
# MIDI instrument (0, a piano) for a staff that names none. Several staves
# are a format-1 file, a track each. A list of bytes.
def score_midi(src, opts = {})
  score_native("eui_score_midi")
  eui_score_midi(src, opts)
end

# The A4 pages as a PDF, the music as vector paths and a grey footer on
# every page: the title, and the page's number out of how many. The file
# is ASCII from end to end, so it travels as a string:
# `{"state": state, "save": score_pdf(src)}` answers a save. `opts`:
# "title", for a source whose header has none.
def score_pdf(src, opts = {})
  score_native("eui_score_pdf")
  eui_score_pdf(src, opts["title"] ?? "")
end

# A number as PDF writes one: two decimals at most.
def score_pdf_num(v)
  r = Math.floor(v * 100.0 + 0.5) / 100.0
  r == Math.floor(r) ? str(int(r)) : str(r)
end

# ---- SVG -------------------------------------------------------------------
#
# The screen's engraving as SVG: for a page, a mail, and a PDF template,
# which keeps an SVG image as vectors. The document `eui-score-web` draws
# for a browser: a `<rect>` a rectangle, a `<path>` a fill — two glyphs'
# contours in one would wind against each other where they overlap and cut
# a hole the engraver never drew — no `<text>` and no font, and
# `currentColor`, so the ink is the colour around it (black in a PDF). Drawn
# from `score_bands`, whichever engraver laid the music out.
#
# `opts`: "width" (px, default 600), "staff_space" (px, default 8), "fill"
# (default "currentColor").

# The whole score as one picture.
def score_svg(src, opts = {})
  score_svg_picture(opts, score_svg_bands(src, opts))
end

# A picture for its titles, if it has any, then one a system: what a PDF
# breaks between pages, as LilyPond breaks a score between systems. A
# system of several staves is a band a staff on a screen, and one picture
# here, its brace across them.
def score_svgs(src, opts = {})
  groups = []
  for bd in score_svg_bands(src, opts)
    groups.push([]) if bd["starts"] || groups.length == 0
    groups[-1].push(bd)
  end
  # A score with no titles has nothing over its first system.
  groups.filter { |bands| bands.any? { |bd| bd["body"] != "" } }.map { |bands| score_svg_picture(opts, bands) }
end

# Bands as one picture, as tall as their bands or as their ink, whichever
# reaches further: a clef or a slur may stand out of the band it is in.
def score_svg_picture(opts, bands)
  top = bands.length > 0 ? bands[0]["y"] : 0
  lo = 0.0
  hi = 0.0
  body = []
  for bd in bands
    at = bd["y"] - top
    lo = score_min(lo, at + bd["lo"])
    hi = score_max(hi, at + score_max(float(bd["h"]), bd["hi"]))
    body.push("<g transform=\"translate(0 " + str(at) + ")\">" + bd["body"] + "</g>") if bd["body"] != ""
  end
  y = Math.floor(lo)
  w = score_pdf_num(opts["width"] ?? 600)
  h = str(int(Math.ceil(hi) - y))
  "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 " + str(int(y)) + " " + w + " " + h + "\" width=\"" + w + "\" height=\"" + h + "\" fill=\"" + (opts["fill"] ?? "currentColor") + "\" role=\"img\">" + body.join("") + "</svg>"
end

# The score as elements of a PDF template: a flow image a system, each
# moving the cursor down and starting a new page when it does not fit.
# `opts` as `score_svg`'s, "width" and "staff_space" in points (default 500
# and 5, LilyPond's 1.75 mm), and "alt", said of the first.
def score_pdf_images(src, opts = {})
  sized = {"width": opts["width"] ?? 500, "staff_space": opts["staff_space"] ?? 5}
  images = []
  for svg, k in score_svgs(src, opts.merge(sized))
    image = {"type": "image", "value": "data:image/svg+xml;base64," + Base64.encode(svg), "width": sized["width"], "flow": true}
    images.push(k == 0 && opts.has_key("alt") ? image.merge({"alt": opts["alt"]}) : image)
  end
  images
end

# The bands, each `{y, h, lo, hi, body, starts}`: its `<rect>`s and
# `<path>`s with its top at 0, how far up and down their ink reaches, and
# whether a system starts with it.
def score_svg_bands(src, opts)
  width = opts["width"] ?? 600
  sp = opts["staff_space"] ?? 8
  engraved = score_layout(src, float(width) / sp, {})
  total = int(Math.ceil(engraved["height"] * sp))
  # Where `score_bands` starts a system: its top line, less the room its
  # highest ink takes.
  starts = engraved["systems"].filter { |sys| (sys["page"] ?? 0) == 0 }.map { |sys|
    score_max(int(Math.floor(sys["top"] * sp + 0.5)) - int(Math.ceil(-sys["reach_hi"] * sp)) - 2, 0)
  }
  score_bands(engraved, sp, {}, total).filter { |bd| bd["h"] > 0 }.map { |bd|
    ext = [0.0, 0.0]
    body = bd["paths"].map { |pa| score_svg_path(pa, ext) }.join("")
    {"y": bd["y"], "h": bd["h"], "lo": ext[0], "hi": ext[1], "starts": starts.include?(bd["y"]), "body": body}
  }
end

# One path: `[1, ink, x, y, w, h]` a rectangle, `[5, ink, commands…]` a fill
# whose commands are `0` move, `1` line, `2` quadratic and `3` cubic curves
# with their points, `4` close (03 §1.1). `ext`, `[lo, hi]`, is widened to
# the y of every point: a curve stays within its control points.
def score_svg_path(pa, ext = [0.0, 0.0])
  if pa[0] == 1
    ext[0] = score_min(ext[0], pa[3])
    ext[1] = score_max(ext[1], pa[3] + pa[5])
    return "<rect x=\"" + score_pdf_num(pa[2]) + "\" y=\"" + score_pdf_num(pa[3]) + "\" width=\"" + score_pdf_num(pa[4]) + "\" height=\"" + score_pdf_num(pa[5]) + "\"/>"
  end
  return "" unless pa[0] == 5

  d = []
  k = 2
  while k < pa.length
    c = pa[k]
    letter = "Z"
    args = 0
    if c == 0
      letter = "M"
      args = 2
    elsif c == 1
      letter = "L"
      args = 2
    elsif c == 2
      letter = "Q"
      args = 4
    elsif c == 3
      letter = "C"
      args = 6
    end
    for j in range(0, args / 2)
      y = pa[k + 2 + 2 * j]
      ext[0] = score_min(ext[0], y)
      ext[1] = score_max(ext[1], y)
    end
    d.push(letter + range(0, args).map { |j| score_pdf_num(pa[k + 1 + j]) }.join(" "))
    k += args + 1
  end
  "<path d=\"" + d.join("") + "\"/>"
end

# ---- A canvas for each system ----------------------------------------------
#
# A page is cut into bands, one canvas each: the titles (or the page
# number), then each system — a staff each in a system of several. A band
# is drawn in its own frame, so an edit on one note redraws, and sends,
# only the band it is in; the others' paths are the same values, and the
# tree's diff sends nothing for them.

# The bands of page `opts["page_index"]` of what `score_layout` answered:
# [{"y": px from the page's top, "h": px, "paths": [...], "lit": [...]}],
# their heights adding up to `total` px. `paths` is the band in the plain
# ink (`opts["colour"]`, a role); `lit`, the paths of the items
# `opts["marks"]` lights — a hash from an item's number, as a string, to
# its role — drawn over it.
def score_bands(engraved, sp, opts, total)
  eui_score_bands(engraved, sp, opts, total)
end

# A page as a column of bands, `total` px tall in all: each its canvas in
# the plain ink and, laid over it, a canvas of what is lit — so lighting a
# note changes the second, a few paths, and never the first.
def score_band_column(engraved, sp, opts, width, total)
  bands = score_bands(engraved, sp, opts, total)
  # A plain box, not `column()`: the bands stack with no gap and nothing else.
  {"k": "box", "s": {"display": "column", "width": width}, "c": bands.filter { |bd| bd["h"] > 0 }.map { |bd|
    {"k": "box", "s": {"display": "stack", "width": width, "height": bd["h"]}, "c": [canvas(width, bd["h"], bd["paths"]), canvas(width, bd["h"], bd["lit"] ?? [])]}
  }}
end
