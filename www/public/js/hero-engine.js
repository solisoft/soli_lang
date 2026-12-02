/* Soli Landing Hero — Single-Binary Solar Astrolabe & Pipeline Engine
   A bespoke architectural canvas backdrop tailored to Soli's centered hero:
     • Multi-plane 3D-tilted concentric astrolabe rings with vernier ticks
     • Polar blueprint meridians reacting subtly to cursor proximity
     • Chamfered 45° architectural conduit rails converging from both flanks
       into the central single-binary core, carrying live execution packets
     • Reactive engine modes synced to the 4 code showcase tabs
       (controller / model / jobs / routes) + CLI copy shockwave
     • Specular spotlight & subtle 3D tilt on the code showcase window
     • Full prefers-reduced-motion, visibilitychange & IntersectionObserver support

   Instant navigation swaps the <body> and runs an external script once per tab,
   so the engine mounts on whatever hero the page has, now and after each
   `soli:load`, and stops when its hero leaves. */
(function () {
  "use strict";

  // The hero the engine runs on, and how to stop it.
  var mounted = null;
  var unmount = null;

  function sync() {
    var container = document.querySelector("[data-soli-hero-bg]");
    if (container === mounted) return;
    if (unmount) unmount();
    unmount = container ? mount(container) : null;
    mounted = unmount ? container : null;
  }

  function mount(container) {
    var canvas = container.querySelector("[data-soli-hero-canvas]");
    if (!canvas || !canvas.getContext) return null;
    var ctx = canvas.getContext("2d");
    if (!ctx) return null;

    var hero = container.closest(".hero") || container.parentElement;
    var reduceMotion = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches;

    // ---------------------------------------------------------------------------
    // Deterministic PRNG for balanced composition across loads
    // ---------------------------------------------------------------------------
    function mulberry32(seed) {
      return function () {
        seed |= 0;
        seed = (seed + 0x6d2b79f5) | 0;
        var t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
        t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
        return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
      };
    }
    var rand = mulberry32(0x5011a57);

    // ---------------------------------------------------------------------------
    // Color helpers & palette synced with home.css custom properties
    // ---------------------------------------------------------------------------
    function parseColor(str, fallback) {
      if (!str) return fallback;
      str = str.trim();
      if (str.charAt(0) === "#") {
        var hex = str.slice(1);
        if (hex.length === 3) {
          hex = hex[0] + hex[0] + hex[1] + hex[1] + hex[2] + hex[2];
        }
        if (hex.length === 6) {
          return [
            parseInt(hex.slice(0, 2), 16),
            parseInt(hex.slice(2, 4), 16),
            parseInt(hex.slice(4, 6), 16)
          ];
        }
      }
      var m = str.match(/rgba?\((\d+)[,\s]+(\d+)[,\s]+(\d+)/);
      if (m) return [+m[1], +m[2], +m[3]];
      return fallback;
    }

    function rgba(rgb, a) {
      if (a <= 0.001) return "rgba(0,0,0,0)";
      var clamped = a > 1 ? 1 : a;
      return "rgba(" + Math.round(rgb[0]) + "," + Math.round(rgb[1]) + "," + Math.round(rgb[2]) + "," + clamped.toFixed(3) + ")";
    }

    function lerpRgb(a, b, t) {
      return [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t
      ];
    }

    var cs = getComputedStyle(document.documentElement);
    var PALETTE = {
      bg: parseColor(cs.getPropertyValue("--bg"), [9, 9, 11]),
      orange: parseColor(cs.getPropertyValue("--accent"), [249, 115, 22]),
      orangeBright: [251, 146, 60],
      amber: [253, 186, 116],
      blue: parseColor(cs.getPropertyValue("--blue"), [56, 189, 248]),
      emerald: parseColor(cs.getPropertyValue("--emerald"), [16, 185, 129]),
      violet: [192, 132, 252],
      ink: parseColor(cs.getPropertyValue("--text"), [250, 250, 250]),
      muted: parseColor(cs.getPropertyValue("--text-muted"), [161, 161, 170]),
      subtle: parseColor(cs.getPropertyValue("--text-subtle"), [113, 113, 122]),
      line: [98, 102, 116]
    };

    var MODE_COLORS = {
      controller: PALETTE.orangeBright,
      model: PALETTE.blue,
      jobs: PALETTE.emerald,
      routes: PALETTE.violet
    };

    // ---------------------------------------------------------------------------
    // Canvas sizing (HiDPI capped at 2x)
    // ---------------------------------------------------------------------------
    var width = 1280;
    var height = 860;
    var dpr = 1;
    var originX = 640;
    var originY = 340;
    var baseRadius = 380;

    function resize() {
      var rect = container.getBoundingClientRect();
      width = Math.max(320, rect.width || window.innerWidth);
      height = Math.max(520, rect.height || 820);
      dpr = Math.min(window.devicePixelRatio || 1, 2);
      canvas.width = Math.round(width * dpr);
      canvas.height = Math.round(height * dpr);
      canvas.style.width = width + "px";
      canvas.style.height = height + "px";
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

      originX = width * 0.5;
      originY = Math.min(height * 0.40, 390);
      baseRadius = Math.max(210, Math.min(width * 0.44, height * 0.56, 520));
      rebuildConduits();
    }

    // ---------------------------------------------------------------------------
    // Interactive state: pointer parallax, scroll depth, active showcase mode
    // ---------------------------------------------------------------------------
    var pointer = { tx: 0, ty: 0, x: 0, y: 0, sx: -9999, sy: -9999, active: false };
    var scrollShift = { target: 0, current: 0 };

    var activeMode = "controller";
    var previewMode = null;
    var modeColorCurrent = PALETTE.orangeBright.slice();
    var modeMix = { controller: 1, model: 0, jobs: 0, routes: 0 };
    var shockwaves = [];

    function triggerShockwave(x, y, col, strength) {
      if (reduceMotion) return;
      shockwaves.push({
        x: x,
        y: y,
        r: 22,
        maxR: baseRadius * (strength || 1.15),
        alpha: 0.72,
        color: col || PALETTE.orangeBright,
        speed: 260 + (strength || 1) * 140
      });
      if (shockwaves.length > 6) shockwaves.shift();
    }

    function setMode(mode, silent) {
      if (!MODE_COLORS[mode]) return;
      var changed = activeMode !== mode;
      activeMode = mode;
      container.setAttribute("data-mode", mode);
      if (changed && !silent) {
        triggerShockwave(originX, originY, MODE_COLORS[mode], 0.95);
      }
      if (reduceMotion) {
        modeColorCurrent = MODE_COLORS[mode].slice();
        for (var k in modeMix) modeMix[k] = (k === mode) ? 1 : 0;
        renderFrame(0);
      }
    }

    var api = window.__soliHero = {
      setMode: function (mode) { setMode(mode, false); },
      previewMode: function (mode) {
        previewMode = (mode && MODE_COLORS[mode]) ? mode : null;
      },
      pulse: function (tone) {
        var col = (tone && PALETTE[tone]) ? PALETTE[tone] : PALETTE.emerald;
        triggerShockwave(originX, originY, col, 1.35);
        // Energize all conduit packets briefly
        for (var i = 0; i < packets.length; i++) {
          packets[i].boost = 1.0;
        }
      }
    };

    // Tactile specular spotlight + gentle 3D tilt on .code-window and .cli-box
    function attachSpotlight(el, withTilt) {
      if (!el || reduceMotion) return;
      el.addEventListener("pointermove", function (e) {
        var r = el.getBoundingClientRect();
        if (!r.width || !r.height) return;
        var lx = e.clientX - r.left;
        var ly = e.clientY - r.top;
        el.style.setProperty("--spot-x", lx.toFixed(1) + "px");
        el.style.setProperty("--spot-y", ly.toFixed(1) + "px");
        el.style.setProperty("--spot-a", "1");
        if (withTilt) {
          // Lock tilt flat when hovering code text so reading/selecting is rock-steady
          var overCode = e.target && e.target.closest && e.target.closest("pre");
          if (overCode) {
            el.style.setProperty("--tilt-x", "0deg");
            el.style.setProperty("--tilt-y", "0deg");
          } else {
            var rx = ((ly / r.height) - 0.5) * -2.2;
            var ry = ((lx / r.width) - 0.5) * 2.2;
            el.style.setProperty("--tilt-x", rx.toFixed(2) + "deg");
            el.style.setProperty("--tilt-y", ry.toFixed(2) + "deg");
          }
        }
      }, { passive: true });
      el.addEventListener("pointerleave", function () {
        el.style.setProperty("--spot-a", "0");
        if (withTilt) {
          el.style.setProperty("--tilt-x", "0deg");
          el.style.setProperty("--tilt-y", "0deg");
        }
      }, { passive: true });
    }

    if (hero) {
      attachSpotlight(hero.querySelector(".code-window"), true);
      attachSpotlight(hero.querySelector(".cli-box"), false);

      hero.addEventListener("pointermove", function (e) {
        var rect = container.getBoundingClientRect();
        if (!rect.width || !rect.height) return;
        var nx = (e.clientX - rect.left) / rect.width;
        var ny = (e.clientY - rect.top) / rect.height;
        pointer.tx = (nx - 0.5) * 2;
        pointer.ty = (ny - 0.5) * 2;
        pointer.sx = e.clientX - rect.left;
        pointer.sy = e.clientY - rect.top;
        pointer.active = true;
      }, { passive: true });

      hero.addEventListener("pointerleave", function () {
        pointer.tx = 0;
        pointer.ty = 0;
        pointer.active = false;
      }, { passive: true });

      // Subtle click ripple when clicking open canvas backdrop (not interactive controls)
      hero.addEventListener("pointerdown", function (e) {
        if (reduceMotion) return;
        if (e.target && e.target.closest && e.target.closest("a, button, .code-window, .cli-box")) return;
        var rect = container.getBoundingClientRect();
        var col = MODE_COLORS[previewMode || activeMode] || PALETTE.orangeBright;
        triggerShockwave(e.clientX - rect.left, e.clientY - rect.top, col, 0.55);
      }, { passive: true });
    }

    function updateScroll() {
      if (!hero) return;
      var rect = hero.getBoundingClientRect();
      var progress = Math.max(-0.4, Math.min(1.4, -rect.top / Math.max(height, 1)));
      scrollShift.target = progress;
    }
    window.addEventListener("scroll", updateScroll, { passive: true });

    // ---------------------------------------------------------------------------
    // 3D Astrolabe Ring Projection
    // Projects a point on a tilted 3D ring centered at (originX, originY)
    // ---------------------------------------------------------------------------
    function projectRingPoint(radius, angle, tiltX, tiltY, zShift, camX, camY) {
      var x0 = Math.cos(angle) * radius;
      var y0 = Math.sin(angle) * radius;
      var z0 = 0;

      // Rotate around X axis (pitch)
      var cosX = Math.cos(tiltX);
      var sinX = Math.sin(tiltX);
      var y1 = y0 * cosX - z0 * sinX;
      var z1 = y0 * sinX + z0 * cosX;

      // Rotate around Y axis (yaw)
      var cosY = Math.cos(tiltY);
      var sinY = Math.sin(tiltY);
      var x2 = x0 * cosY + z1 * sinY;
      var z2 = -x0 * sinY + z1 * cosY;

      var focal = 1180;
      var z = focal + z2 + zShift;
      var scale = focal / Math.max(320, z);
      var px = originX + (x2 + camX) * scale;
      var py = originY + (y1 + camY) * scale;
      // Depth brightness: front arc slightly crisper, back arc softly receded
      var depth = Math.max(0.32, Math.min(1.0, (scale - 0.62) / 0.58));
      return { x: px, y: py, s: scale, depth: depth };
    }

    // ---------------------------------------------------------------------------
    // Concentric Astrolabe Rings Definition
    // ---------------------------------------------------------------------------
    var rings = [
      {
        // Inner VM bytecode cycle ring
        rFactor: 0.30,
        baseTiltX: 0.62,
        baseTiltY: -0.14,
        speed: 0.14,
        ticks: 36,
        majorEvery: 6,
        segments: 3,
        dash: [6, 8],
        tone: "primary",
        depthParallax: 1.35,
        zShift: -40
      },
      {
        // Precision vernier calibration ring
        rFactor: 0.47,
        baseTiltX: 0.54,
        baseTiltY: 0.10,
        speed: -0.075,
        ticks: 72,
        majorEvery: 6,
        segments: 0,
        dash: null,
        tone: "vernier",
        depthParallax: 1.05,
        zShift: 0
      },
      {
        // Primary luminous solar orbit ring (carries active mode sweep arcs)
        rFactor: 0.66,
        baseTiltX: 0.46,
        baseTiltY: -0.08,
        speed: 0.055,
        ticks: 24,
        majorEvery: 4,
        segments: 4,
        dash: null,
        tone: "solar",
        depthParallax: 0.85,
        zShift: 35
      },
      {
        // Counter-rotating architectural subsystem ring
        rFactor: 0.86,
        baseTiltX: 0.38,
        baseTiltY: 0.07,
        speed: -0.036,
        ticks: 48,
        majorEvery: 8,
        segments: 6,
        dash: [3, 9],
        tone: "outer",
        depthParallax: 0.62,
        zShift: 75
      },
      {
        // Wide horizon halo ring framing the flanks & code window shoulders
        rFactor: 1.12,
        baseTiltX: 0.30,
        baseTiltY: -0.04,
        speed: 0.02,
        ticks: 0,
        majorEvery: 0,
        segments: 0,
        dash: null,
        tone: "horizon",
        depthParallax: 0.42,
        zShift: 120
      }
    ];

    // Orbital micro-satellites riding the rings
    var satellites = [
      { ring: 0, angle: 0.4, speed: 0.42, r: 2.8, tone: "orange" },
      { ring: 0, angle: 3.5, speed: 0.42, r: 2.2, tone: "mode" },
      { ring: 2, angle: 1.1, speed: 0.24, r: 3.4, tone: "orange" },
      { ring: 2, angle: 3.2, speed: 0.24, r: 2.6, tone: "mode" },
      { ring: 2, angle: 5.2, speed: 0.24, r: 2.4, tone: "orange" },
      { ring: 3, angle: 0.7, speed: -0.17, r: 2.8, tone: "mode" },
      { ring: 3, angle: 3.9, speed: -0.17, r: 2.6, tone: "orange" }
    ];

    // ---------------------------------------------------------------------------
    // Converging 45° Architectural Conduit Rails (Flanks -> Central Core)
    // ---------------------------------------------------------------------------
    var conduitSpecs = [
      // Left flank rails (Ingress, MVC, LiveView, Toolchain)
      { side: -1, yStart: 0.13, yMid: 0.19, targetAngle: Math.PI * 1.16, mode: "controller", label: "HTTP/2 · router",     tagX: 0.036 },
      { side: -1, yStart: 0.29, yMid: 0.31, targetAngle: Math.PI * 1.04, mode: "controller", label: "MVC · zero-import",   tagX: 0.026 },
      { side: -1, yStart: 0.46, yMid: 0.44, targetAngle: Math.PI * 0.92, mode: "model",      label: "LIVEVIEW · ws",       tagX: 0.034 },
      { side: -1, yStart: 0.65, yMid: 0.58, targetAngle: Math.PI * 0.80, mode: "jobs",       label: "TAILWIND · auto",     tagX: 0.028 },
      { side: -1, yStart: 0.82, yMid: 0.70, targetAngle: Math.PI * 0.68, mode: "routes",     label: "SPEC · parallel",     tagX: 0.044 },

      // Right flank rails (Enterprise SSO, Rust Bytecode VM, SoliDB, Jobs, Factur-X)
      { side:  1, yStart: 0.14, yMid: 0.20, targetAngle: -Math.PI * 0.16, mode: "routes",     label: "SAML · OIDC · SCIM", tagX: 0.964 },
      { side:  1, yStart: 0.29, yMid: 0.32, targetAngle: -Math.PI * 0.04, mode: "controller", label: "RUST VM · 1 binary", tagX: 0.974 },
      { side:  1, yStart: 0.47, yMid: 0.45, targetAngle:  Math.PI * 0.08, mode: "model",      label: "SOLIDB · msgpack",   tagX: 0.966 },
      { side:  1, yStart: 0.65, yMid: 0.59, targetAngle:  Math.PI * 0.20, mode: "jobs",       label: "JOBS · in-process",  tagX: 0.972 },
      { side:  1, yStart: 0.81, yMid: 0.70, targetAngle:  Math.PI * 0.32, mode: "jobs",       label: "FACTUR-X · pdf/a",   tagX: 0.956 }
    ];

    var conduits = [];
    var packets = [];

    function buildPolylineMetrics(pts) {
      var segs = [];
      var total = 0;
      for (var i = 0; i < pts.length - 1; i++) {
        var dx = pts[i + 1].x - pts[i].x;
        var dy = pts[i + 1].y - pts[i].y;
        var len = Math.sqrt(dx * dx + dy * dy);
        segs.push({ a: pts[i], b: pts[i + 1], len: len, start: total });
        total += len;
      }
      return { pts: pts, segs: segs, total: Math.max(1, total) };
    }

    function samplePolyline(poly, u) {
      var target = Math.max(0, Math.min(1, u)) * poly.total;
      for (var i = 0; i < poly.segs.length; i++) {
        var s = poly.segs[i];
        if (target <= s.start + s.len || i === poly.segs.length - 1) {
          var lt = s.len > 0 ? (target - s.start) / s.len : 0;
          return {
            x: s.a.x + (s.b.x - s.a.x) * lt,
            y: s.a.y + (s.b.y - s.a.y) * lt
          };
        }
      }
      return poly.pts[0];
    }

    function rebuildConduits() {
      conduits = [];
      var outerRing = rings[3]; // Junction onto Ring 4 perimeter
      var rTarget = baseRadius * outerRing.rFactor;

      for (var i = 0; i < conduitSpecs.length; i++) {
        var sp = conduitSpecs[i];
        var sx = sp.side < 0 ? -12 : width + 12;
        var sy = height * sp.yStart;

        // Target junction point on the astrolabe outer ring (at neutral tilt)
        var j = projectRingPoint(rTarget, sp.targetAngle, outerRing.baseTiltX, outerRing.baseTiltY, outerRing.zShift, 0, 0);

        // Compute clean 45-degree chamfered routing from viewport edge -> elbow1 -> elbow2 -> junction
        var runIn = Math.max(48, width * (0.10 + (i % 3) * 0.032));
        var x1 = sp.side < 0 ? runIn : width - runIn;
        var y1 = sy;

        var dy = j.y - y1;
        var chamfer = Math.min(Math.abs(dy), Math.max(28, Math.abs(j.x - x1) * 0.45));
        var x2 = x1 + (sp.side < 0 ? chamfer : -chamfer);
        var y2 = y1 + (dy >= 0 ? chamfer : -chamfer);

        // Subtle second chamfer if vertical offset remains
        var pts = [
          { x: sx, y: sy },
          { x: x1, y: y1 },
          { x: x2, y: y2 }
        ];
        if (Math.abs(j.y - y2) > 10) {
          var x3 = j.x + (sp.side < 0 ? -Math.abs(j.y - y2) : Math.abs(j.y - y2));
          // Keep monotonic x progression toward center
          if ((sp.side < 0 && x3 > x2 + 12 && x3 < j.x - 6) ||
              (sp.side > 0 && x3 < x2 - 12 && x3 > j.x + 6)) {
            pts.push({ x: x3, y: y2 });
          }
        }
        pts.push({ x: j.x, y: j.y });

        var poly = buildPolylineMetrics(pts);
        conduits.push({
          spec: sp,
          poly: poly,
          junction: j,
          ping: 0,
          labelPos: {
            x: sp.side < 0 ? Math.max(18, width * sp.tagX) : Math.min(width - 18, width * sp.tagX),
            y: sy - 8
          }
        });
      }

      // Initialize or re-bind signal packets along conduits
      if (packets.length === 0) {
        for (var c = 0; c < conduits.length; c++) {
          // 2 staggered packets per conduit (some inbound, subtle outbound reply)
          packets.push({
            conduit: c,
            t: rand(),
            dir: 1,
            speed: 0.16 + rand() * 0.11,
            tone: c % 2 === 0 ? "orange" : "mode",
            boost: 0
          });
          if (c % 2 === 0) {
            packets.push({
              conduit: c,
              t: (rand() + 0.5) % 1,
              dir: -1,
              speed: 0.13 + rand() * 0.08,
              tone: "mode",
              boost: 0
            });
          }
        }
      }
    }

    // ---------------------------------------------------------------------------
    // Sparse Ambient Solar Embers (orbital drift, never noisy)
    // ---------------------------------------------------------------------------
    var embers = [];
    for (var ei = 0; ei < 38; ei++) {
      embers.push({
        angle: rand() * Math.PI * 2,
        rNorm: 0.28 + rand() * 1.15,
        speed: (rand() < 0.5 ? 1 : -1) * (0.02 + rand() * 0.055),
        size: 0.9 + rand() * 1.5,
        depth: 0.4 + rand() * 0.9,
        phase: rand() * Math.PI * 2,
        tone: rand() < 0.65 ? "orange" : "mode"
      });
    }

    resize();

    // ---------------------------------------------------------------------------
    // Layer 1: Solar Corona & Cursor Caustic Light Field
    // ---------------------------------------------------------------------------
    function drawSolarField(t, camX, camY) {
      var cx = originX + camX * 0.45;
      var cy = originY + camY * 0.45;
      var breath = 1 + 0.04 * Math.sin(t * 0.55);

      // Primary warm solar orange core corona
      var rCore = baseRadius * 0.98 * breath;
      var gCore = ctx.createRadialGradient(cx, cy, rCore * 0.05, cx, cy, rCore);
      gCore.addColorStop(0, rgba(PALETTE.orange, 0.13));
      gCore.addColorStop(0.38, rgba(PALETTE.orange, 0.065));
      gCore.addColorStop(0.72, rgba(modeColorCurrent, 0.028));
      gCore.addColorStop(1, rgba(PALETTE.orange, 0));
      ctx.fillStyle = gCore;
      ctx.fillRect(0, 0, width, height);

      // Secondary subtle off-axis harmonic glow in the active tab color
      var sx = originX + Math.cos(t * 0.18) * baseRadius * 0.48 - camX * 0.25;
      var sy = originY + Math.sin(t * 0.15) * baseRadius * 0.24 - camY * 0.25;
      var rSec = baseRadius * 0.82;
      var gSec = ctx.createRadialGradient(sx, sy, 0, sx, sy, rSec);
      gSec.addColorStop(0, rgba(modeColorCurrent, 0.085));
      gSec.addColorStop(0.55, rgba(modeColorCurrent, 0.025));
      gSec.addColorStop(1, rgba(modeColorCurrent, 0));
      ctx.fillStyle = gSec;
      ctx.fillRect(0, 0, width, height);

      // Subtle cursor caustic light field
      if (pointer.active && !reduceMotion) {
        var gCur = ctx.createRadialGradient(pointer.sx, pointer.sy, 0, pointer.sx, pointer.sy, 240);
        gCur.addColorStop(0, rgba(modeColorCurrent, 0.08));
        gCur.addColorStop(0.45, rgba(PALETTE.orange, 0.035));
        gCur.addColorStop(1, rgba(PALETTE.orange, 0));
        ctx.fillStyle = gCur;
        ctx.beginPath();
        ctx.arc(pointer.sx, pointer.sy, 240, 0, Math.PI * 2);
        ctx.fill();
      }
    }

    // ---------------------------------------------------------------------------
    // Layer 2: Subtle Polar Blueprint Meridians (Swiss watchmaker / compiler dial)
    // ---------------------------------------------------------------------------
    function drawPolarGrid(t, camX, camY) {
      var cx = originX + camX * 0.22;
      var cy = originY + camY * 0.22;
      var spokeCount = 16;
      var rInner = baseRadius * 0.28;
      var rOuter = Math.max(width, height) * 0.78;
      var slowRot = t * 0.008;

      ctx.lineWidth = 1;
      for (var i = 0; i < spokeCount; i++) {
        var ang = (i / spokeCount) * Math.PI * 2 + slowRot;
        var x1 = cx + Math.cos(ang) * rInner;
        var y1 = cy + Math.sin(ang) * rInner * 0.82;
        var x2 = cx + Math.cos(ang) * rOuter;
        var y2 = cy + Math.sin(ang) * rOuter * 0.82;

        var isCardinal = i % 4 === 0;
        var grad = ctx.createLinearGradient(x1, y1, x2, y2);
        grad.addColorStop(0, rgba(PALETTE.line, 0));
        grad.addColorStop(0.24, rgba(isCardinal ? PALETTE.orange : PALETTE.line, isCardinal ? 0.095 : 0.065));
        grad.addColorStop(0.68, rgba(PALETTE.line, 0.035));
        grad.addColorStop(1, rgba(PALETTE.line, 0));

        ctx.strokeStyle = grad;
        ctx.beginPath();
        ctx.moveTo(x1, y1);
        ctx.lineTo(x2, y2);
        ctx.stroke();
      }
    }

    // ---------------------------------------------------------------------------
    // Layer 3: Converging Chamfered Conduit Rails & Signal Packets
    // ---------------------------------------------------------------------------
    function drawConduits(t, dt, camX, camY) {
      var focusMode = previewMode || activeMode;
      var isCompact = width < 820;
      var shiftX = camX * 0.35;
      var shiftY = camY * 0.35;

      for (var i = 0; i < conduits.length; i++) {
        var c = conduits[i];
        if (c.ping > 0) c.ping = Math.max(0, c.ping - dt * 1.4);

        var isFocused = c.spec.mode === focusMode;
        var railColor = isFocused ? MODE_COLORS[c.spec.mode] : PALETTE.line;
        var railAlpha = isFocused ? 0.42 : 0.20;
        if (isCompact) railAlpha *= 0.65;

        // Draw chamfered polyline trace
        ctx.save();
        ctx.translate(shiftX, shiftY);

        ctx.beginPath();
        ctx.moveTo(c.poly.pts[0].x, c.poly.pts[0].y);
        for (var p = 1; p < c.poly.pts.length; p++) {
          ctx.lineTo(c.poly.pts[p].x, c.poly.pts[p].y);
        }

        if (isFocused) {
          ctx.strokeStyle = rgba(railColor, 0.09);
          ctx.lineWidth = 4.5;
          ctx.stroke();
        }
        ctx.strokeStyle = rgba(railColor, railAlpha);
        ctx.lineWidth = isFocused ? 1.35 : 0.95;
        ctx.stroke();

        // Tiny elbow solder nodes at chamfer vertices
        for (var v = 1; v < c.poly.pts.length - 1; v++) {
          var vp = c.poly.pts[v];
          ctx.fillStyle = rgba(isFocused ? railColor : PALETTE.subtle, isFocused ? 0.7 : 0.28);
          ctx.beginPath();
          ctx.arc(vp.x, vp.y, isFocused ? 2.0 : 1.3, 0, Math.PI * 2);
          ctx.fill();
        }

        // Junction node on the astrolabe ring + arrival ripple
        var j = c.junction;
        if (c.ping > 0.02) {
          var rp = 1 - c.ping;
          ctx.strokeStyle = rgba(railColor, c.ping * 0.65);
          ctx.lineWidth = 1.15;
          ctx.beginPath();
          ctx.arc(j.x, j.y, 3 + rp * 18, 0, Math.PI * 2);
          ctx.stroke();
        }
        ctx.fillStyle = rgba(PALETTE.bg, 0.92);
        ctx.beginPath();
        ctx.arc(j.x, j.y, 3.4, 0, Math.PI * 2);
        ctx.fill();
        ctx.strokeStyle = rgba(isFocused ? railColor : PALETTE.orange, isFocused ? 0.9 : 0.42);
        ctx.lineWidth = 1.2;
        ctx.stroke();

        // Subtle architectural micro-labels on wide viewports (cleanly outside center column)
        if (width >= 1120) {
          var lx = c.labelPos.x;
          var ly = c.labelPos.y;
          var labelAlpha = isFocused ? 0.82 : 0.38;
          ctx.font = "500 10px 'JetBrains Mono', monospace";
          ctx.textAlign = c.spec.side < 0 ? "left" : "right";
          ctx.fillStyle = rgba(isFocused ? railColor : PALETTE.muted, labelAlpha);
          ctx.fillText(c.spec.label, lx, ly);

          // Status indicator dot beside active subsystem label
          if (isFocused) {
            var tw = ctx.measureText(c.spec.label).width;
            var dxDot = c.spec.side < 0 ? lx + tw + 7 : lx - tw - 7;
            var blink = 0.55 + 0.45 * Math.sin(t * 4.0 + i);
            ctx.fillStyle = rgba(railColor, 0.85 * blink);
            ctx.beginPath();
            ctx.arc(dxDot, ly - 3, 2.2, 0, Math.PI * 2);
            ctx.fill();
          }
        }

        ctx.restore();
      }

      // Reset textAlign
      ctx.textAlign = "left";

      // Draw luminous execution packets racing along the conduits
      ctx.save();
      ctx.translate(shiftX, shiftY);
      for (var pi = 0; pi < packets.length; pi++) {
        var pkt = packets[pi];
        var cd = conduits[pkt.conduit];
        if (!cd) continue;

        var isAct = cd.spec.mode === focusMode;
        var mult = (isAct ? 1.45 : 0.9) + pkt.boost * 1.4;
        if (!reduceMotion) {
          pkt.t += dt * pkt.speed * mult * pkt.dir;
          if (pkt.boost > 0) pkt.boost = Math.max(0, pkt.boost - dt * 1.1);
          if (pkt.dir > 0 && pkt.t >= 1) {
            pkt.t -= 1;
            cd.ping = 1.0;
          } else if (pkt.dir < 0 && pkt.t <= 0) {
            pkt.t += 1;
          }
        }

        var head = samplePolyline(cd.poly, pkt.t);
        var tailSpan = isAct ? 0.14 : 0.09;
        var tailT = Math.max(0, Math.min(1, pkt.t - tailSpan * pkt.dir));
        var tail = samplePolyline(cd.poly, tailT);

        var pCol = isAct
          ? MODE_COLORS[cd.spec.mode]
          : (pkt.tone === "orange" ? PALETTE.orangeBright : modeColorCurrent);
        var pAlpha = (isAct ? 0.92 : 0.42) * (isCompact ? 0.7 : 1.0);

        // Tapered luminous packet tail
        var gTail = ctx.createLinearGradient(tail.x, tail.y, head.x, head.y);
        gTail.addColorStop(0, rgba(pCol, 0));
        gTail.addColorStop(1, rgba(pCol, pAlpha));
        ctx.strokeStyle = gTail;
        ctx.lineWidth = isAct ? 2.2 : 1.4;
        ctx.beginPath();
        ctx.moveTo(tail.x, tail.y);
        ctx.lineTo(head.x, head.y);
        ctx.stroke();

        // Packet incandescent head
        var gHead = ctx.createRadialGradient(head.x, head.y, 0.5, head.x, head.y, isAct ? 9 : 6);
        gHead.addColorStop(0, rgba(PALETTE.ink, pAlpha * 0.95));
        gHead.addColorStop(0.35, rgba(pCol, pAlpha * 0.85));
        gHead.addColorStop(1, rgba(pCol, 0));
        ctx.fillStyle = gHead;
        ctx.beginPath();
        ctx.arc(head.x, head.y, isAct ? 9 : 6, 0, Math.PI * 2);
        ctx.fill();
      }
      ctx.restore();
    }

    // ---------------------------------------------------------------------------
    // Layer 4: Multi-Plane Precision 3D Astrolabe Rings + Mode Signatures
    // ---------------------------------------------------------------------------
    function drawAstrolabe(t, camX, camY) {
      var scrollExpand = 1 + scrollShift.current * 0.08;
      var pointerPitch = pointer.y * 0.16;
      var pointerYaw = pointer.x * 0.20;
      var driftPitch = reduceMotion ? 0 : Math.sin(t * 0.24) * 0.045;
      var driftYaw = reduceMotion ? 0 : Math.cos(t * 0.19) * 0.055;

      for (var ri = 0; ri < rings.length; ri++) {
        var ring = rings[ri];
        var radius = baseRadius * ring.rFactor * scrollExpand;
        var tiltX = ring.baseTiltX + pointerPitch * ring.depthParallax + driftPitch;
        var tiltY = ring.baseTiltY + pointerYaw * ring.depthParallax + driftYaw;
        var rot = reduceMotion ? 0 : t * ring.speed;
        var rCamX = camX * ring.depthParallax;
        var rCamY = camY * ring.depthParallax;

        var steps = 96;
        var pts = new Array(steps + 1);
        for (var s = 0; s <= steps; s++) {
          var ang = (s / steps) * Math.PI * 2 + rot;
          pts[s] = projectRingPoint(radius, ang, tiltX, tiltY, ring.zShift, rCamX, rCamY);
        }

        // Base architectural ring stroke
        ctx.save();
        if (ring.dash) ctx.setLineDash(ring.dash);
        ctx.beginPath();
        ctx.moveTo(pts[0].x, pts[0].y);
        for (var k = 1; k <= steps; k++) {
          ctx.lineTo(pts[k].x, pts[k].y);
        }

        if (ring.tone === "solar") {
          // Soft bloom understroke
          ctx.strokeStyle = rgba(PALETTE.orange, 0.10);
          ctx.lineWidth = 4.5;
          ctx.stroke();
          ctx.strokeStyle = rgba(PALETTE.orangeBright, 0.34);
          ctx.lineWidth = 1.25;
          ctx.stroke();
        } else if (ring.tone === "primary") {
          ctx.strokeStyle = rgba(modeColorCurrent, 0.30);
          ctx.lineWidth = 1.15;
          ctx.stroke();
        } else if (ring.tone === "vernier") {
          ctx.strokeStyle = rgba(PALETTE.line, 0.36);
          ctx.lineWidth = 1.0;
          ctx.stroke();
        } else if (ring.tone === "outer") {
          ctx.strokeStyle = rgba(PALETTE.line, 0.30);
          ctx.lineWidth = 1.0;
          ctx.stroke();
        } else {
          ctx.strokeStyle = rgba(PALETTE.line, 0.18);
          ctx.lineWidth = 0.9;
          ctx.stroke();
        }
        ctx.setLineDash([]);
        ctx.restore();

        // Vernier calibration ticks around the ring
        if (ring.ticks > 0) {
          for (var ti = 0; ti < ring.ticks; ti++) {
            var tAng = (ti / ring.ticks) * Math.PI * 2 + rot;
            var isMajor = ring.majorEvery > 0 && (ti % ring.majorEvery === 0);
            var tickLen = isMajor ? 10 : 4.5;
            var pIn = projectRingPoint(radius - tickLen * 0.5, tAng, tiltX, tiltY, ring.zShift, rCamX, rCamY);
            var pOut = projectRingPoint(radius + tickLen * 0.5, tAng, tiltX, tiltY, ring.zShift, rCamX, rCamY);

            // Cursor proximity brightens nearby calibration ticks
            var proxBoost = 0;
            if (pointer.active && !reduceMotion) {
              var ddx = pOut.x - pointer.sx;
              var ddy = pOut.y - pointer.sy;
              var d2 = ddx * ddx + ddy * ddy;
              if (d2 < 170 * 170) {
                proxBoost = (1 - Math.sqrt(d2) / 170);
              }
            }

            // Jobs mode: rhythmic cron escapement sweep around the vernier ring
            var jobsPulse = 0;
            if (ring.tone === "vernier" && modeMix.jobs > 0.05) {
              var cronHead = ((t * 0.45) % 1) * ring.ticks;
              var distT = (ti - cronHead + ring.ticks) % ring.ticks;
              if (distT < 8) {
                jobsPulse = (1 - distT / 8) * modeMix.jobs;
              }
            }

            var tCol = (jobsPulse > 0.2)
              ? PALETTE.emerald
              : (isMajor ? (ring.tone === "solar" ? PALETTE.orangeBright : modeColorCurrent) : PALETTE.subtle);
            var tAlpha = (isMajor ? 0.46 : 0.20) * pOut.depth + proxBoost * 0.45 + jobsPulse * 0.55;

            ctx.strokeStyle = rgba(tCol, Math.min(0.95, tAlpha));
            ctx.lineWidth = isMajor ? 1.35 : 0.9;
            ctx.beginPath();
            ctx.moveTo(pIn.x, pIn.y);
            ctx.lineTo(pOut.x, pOut.y);
            ctx.stroke();
          }
        }

        // Luminous orbital arc sweeps along the Solar Ring (Ring 3) & Inner Ring (Ring 1)
        if (ring.tone === "solar" || ring.tone === "primary") {
          var sweepCount = ring.tone === "solar" ? 3 : 2;
          var arcSpan = ring.tone === "solar" ? 0.52 : 0.68;
          var sweepSpeed = ring.tone === "solar" ? 0.28 : -0.36;

          for (var sw = 0; sw < sweepCount; sw++) {
            var baseA = (sw / sweepCount) * Math.PI * 2 + (reduceMotion ? 0 : t * sweepSpeed);
            var arcSteps = 22;
            var swCol = (sw % 2 === 0) ? PALETTE.orangeBright : modeColorCurrent;

            for (var as = 0; as < arcSteps; as++) {
              var u0 = as / arcSteps;
              var u1 = (as + 1) / arcSteps;
              var p0 = projectRingPoint(radius, baseA + u0 * arcSpan, tiltX, tiltY, ring.zShift, rCamX, rCamY);
              var p1 = projectRingPoint(radius, baseA + u1 * arcSpan, tiltX, tiltY, ring.zShift, rCamX, rCamY);
              var fade = Math.pow(u1, 1.8) * p1.depth;

              ctx.strokeStyle = rgba(swCol, (ring.tone === "solar" ? 0.78 : 0.52) * fade);
              ctx.lineWidth = (ring.tone === "solar" ? 2.2 : 1.6) * p1.s;
              ctx.beginPath();
              ctx.moveTo(p0.x, p0.y);
              ctx.lineTo(p1.x, p1.y);
              ctx.stroke();
            }

            // Leading incandescent tip
            var tip = projectRingPoint(radius, baseA + arcSpan, tiltX, tiltY, ring.zShift, rCamX, rCamY);
            var tipG = ctx.createRadialGradient(tip.x, tip.y, 0.5, tip.x, tip.y, 11 * tip.s);
            tipG.addColorStop(0, rgba(PALETTE.ink, 0.85 * tip.depth));
            tipG.addColorStop(0.35, rgba(swCol, 0.75 * tip.depth));
            tipG.addColorStop(1, rgba(swCol, 0));
            ctx.fillStyle = tipG;
            ctx.beginPath();
            ctx.arc(tip.x, tip.y, 11 * tip.s, 0, Math.PI * 2);
            ctx.fill();
          }
        }
      }

      // Mode-specific architectural geometric overlays (subtle, crisp, reactive)
      drawModeSignature(t, scrollExpand, pointerPitch, pointerYaw, driftPitch, driftYaw, camX, camY);

      // Orbital micro-satellites
      for (var si = 0; si < satellites.length; si++) {
        var sat = satellites[si];
        var sRing = rings[sat.ring];
        var sRad = baseRadius * sRing.rFactor * scrollExpand;
        var sTiltX = sRing.baseTiltX + pointerPitch * sRing.depthParallax + driftPitch;
        var sTiltY = sRing.baseTiltY + pointerYaw * sRing.depthParallax + driftYaw;
        var sAng = sat.angle + (reduceMotion ? 0 : t * sat.speed);
        var sp = projectRingPoint(sRad, sAng, sTiltX, sTiltY, sRing.zShift, camX * sRing.depthParallax, camY * sRing.depthParallax);

        var sCol = sat.tone === "orange" ? PALETTE.orangeBright : modeColorCurrent;
        var haloR = sat.r * 4.2 * sp.s;
        var hGrad = ctx.createRadialGradient(sp.x, sp.y, 0.5, sp.x, sp.y, haloR);
        hGrad.addColorStop(0, rgba(sCol, 0.55 * sp.depth));
        hGrad.addColorStop(1, rgba(sCol, 0));
        ctx.fillStyle = hGrad;
        ctx.beginPath();
        ctx.arc(sp.x, sp.y, haloR, 0, Math.PI * 2);
        ctx.fill();

        ctx.fillStyle = rgba(PALETTE.ink, 0.92 * sp.depth);
        ctx.beginPath();
        ctx.arc(sp.x, sp.y, Math.max(1.2, sat.r * 0.58 * sp.s), 0, Math.PI * 2);
        ctx.fill();
      }
    }

    // Distinct refined geometry per active showcase tab
    function drawModeSignature(t, scrollExpand, pPitch, pYaw, dPitch, dYaw, camX, camY) {
      // 1. Model / SoliDB mode: 6 radial storage channel nodes linking Ring 1 -> Ring 3
      if (modeMix.model > 0.03) {
        var mA = modeMix.model;
        var rIn = rings[0], rOut = rings[2];
        for (var i = 0; i < 6; i++) {
          var ang = (i / 6) * Math.PI * 2 + (reduceMotion ? 0 : t * 0.09);
          var p1 = projectRingPoint(baseRadius * rIn.rFactor * scrollExpand, ang, rIn.baseTiltX + pPitch * rIn.depthParallax + dPitch, rIn.baseTiltY + pYaw * rIn.depthParallax + dYaw, rIn.zShift, camX * rIn.depthParallax, camY * rIn.depthParallax);
          var p2 = projectRingPoint(baseRadius * rOut.rFactor * scrollExpand, ang, rOut.baseTiltX + pPitch * rOut.depthParallax + dPitch, rOut.baseTiltY + pYaw * rOut.depthParallax + dYaw, rOut.zShift, camX * rOut.depthParallax, camY * rOut.depthParallax);

          ctx.strokeStyle = rgba(PALETTE.blue, 0.28 * mA * p2.depth);
          ctx.lineWidth = 1.1;
          ctx.setLineDash([3, 5]);
          ctx.lineDashOffset = reduceMotion ? 0 : -t * 18;
          ctx.beginPath();
          ctx.moveTo(p1.x, p1.y);
          ctx.lineTo(p2.x, p2.y);
          ctx.stroke();
          ctx.setLineDash([]);

          ctx.fillStyle = rgba(PALETTE.blue, 0.72 * mA * p2.depth);
          ctx.beginPath();
          ctx.arc(p2.x, p2.y, 2.6 * p2.s, 0, Math.PI * 2);
          ctx.fill();
        }
      }

      // 2. Enterprise SSO & GDPR mode: concentric cryptographic shield brackets on Ring 3
      if (modeMix.routes > 0.03) {
        var rA = modeMix.routes;
        var shRing = rings[2];
        var shR = baseRadius * (shRing.rFactor + 0.07) * scrollExpand;
        var shTiltX = shRing.baseTiltX + pPitch * shRing.depthParallax + dPitch;
        var shTiltY = shRing.baseTiltY + pYaw * shRing.depthParallax + dYaw;
        var shRot = reduceMotion ? 0 : -t * 0.11;

        for (var b = 0; b < 8; b++) {
          var bStart = (b / 8) * Math.PI * 2 + shRot;
          var bEnd = bStart + 0.34;
          ctx.beginPath();
          for (var k = 0; k <= 10; k++) {
            var pt = projectRingPoint(shR, bStart + (k / 10) * (bEnd - bStart), shTiltX, shTiltY, shRing.zShift, camX * shRing.depthParallax, camY * shRing.depthParallax);
            if (k === 0) ctx.moveTo(pt.x, pt.y); else ctx.lineTo(pt.x, pt.y);
          }
          ctx.strokeStyle = rgba(PALETTE.violet, 0.46 * rA);
          ctx.lineWidth = 1.6;
          ctx.stroke();
        }
      }
    }

    // ---------------------------------------------------------------------------
    // Layer 5: Radial Shockwaves (Tab Switch / CLI Copy / Backdrop Click)
    // ---------------------------------------------------------------------------
    function drawShockwaves(dt) {
      for (var i = shockwaves.length - 1; i >= 0; i--) {
        var sw = shockwaves[i];
        sw.r += sw.speed * dt;
        var progress = sw.r / sw.maxR;
        if (progress >= 1) {
          shockwaves.splice(i, 1);
          continue;
        }
        var fade = (1 - progress) * (1 - progress) * sw.alpha;
        ctx.strokeStyle = rgba(sw.color, fade);
        ctx.lineWidth = Math.max(0.8, 2.2 * (1 - progress));
        ctx.beginPath();
        ctx.ellipse(sw.x, sw.y, sw.r, sw.r * 0.84, 0, 0, Math.PI * 2);
        ctx.stroke();
      }
    }

    // ---------------------------------------------------------------------------
    // Layer 6: Sparse Orbital Solar Embers
    // ---------------------------------------------------------------------------
    function drawEmbers(t, camX, camY) {
      for (var i = 0; i < embers.length; i++) {
        var e = embers[i];
        var ang = e.angle + (reduceMotion ? 0 : t * e.speed);
        var rad = baseRadius * e.rNorm;
        var ex = originX + Math.cos(ang) * rad + camX * e.depth;
        var ey = originY + Math.sin(ang) * rad * 0.74 + camY * e.depth;
        if (ex < -16 || ex > width + 16 || ey < -16 || ey > height + 16) continue;

        var twinkle = 0.45 + 0.55 * Math.sin(t * 1.6 + e.phase);
        var col = e.tone === "orange" ? PALETTE.amber : modeColorCurrent;
        ctx.fillStyle = rgba(col, 0.34 * twinkle);
        ctx.beginPath();
        ctx.arc(ex, ey, e.size, 0, Math.PI * 2);
        ctx.fill();
      }
    }

    // ---------------------------------------------------------------------------
    // Animation Loop
    // ---------------------------------------------------------------------------
    var elapsed = 0;
    var lastNow = 0;
    var rafId = null;
    var isVisible = true;

    function renderFrame(dt) {
      elapsed += dt;
      var lerpRate = reduceMotion ? 1 : Math.min(1, dt * 4.2);

      pointer.x += (pointer.tx - pointer.x) * lerpRate;
      pointer.y += (pointer.ty - pointer.y) * lerpRate;
      scrollShift.current += (scrollShift.target - scrollShift.current) * lerpRate;

      var targetMode = previewMode || activeMode;
      var targetColor = MODE_COLORS[targetMode] || PALETTE.orangeBright;
      modeColorCurrent = lerpRgb(modeColorCurrent, targetColor, reduceMotion ? 1 : Math.min(1, dt * 4.5));

      for (var mk in modeMix) {
        var tgt = mk === targetMode ? 1 : 0;
        modeMix[mk] += (tgt - modeMix[mk]) * (reduceMotion ? 1 : Math.min(1, dt * 4.8));
      }

      var camX = -pointer.x * 26;
      var camY = -pointer.y * 18 - scrollShift.current * 44;

      ctx.clearRect(0, 0, width, height);

      drawSolarField(elapsed, camX, camY);
      drawPolarGrid(elapsed, camX, camY);
      drawConduits(elapsed, dt, camX, camY);
      drawAstrolabe(elapsed, camX, camY);
      drawShockwaves(dt);
      drawEmbers(elapsed, camX, camY);
    }

    function tick(now) {
      if (!isVisible || document.hidden) {
        rafId = null;
        return;
      }
      var dt = lastNow ? Math.min(0.05, (now - lastNow) / 1000) : 0.016;
      lastNow = now;
      renderFrame(dt);
      rafId = window.requestAnimationFrame(tick);
    }

    function start() {
      if (reduceMotion) {
        renderFrame(0);
        return;
      }
      if (!rafId && isVisible && !document.hidden) {
        lastNow = 0;
        rafId = window.requestAnimationFrame(tick);
      }
    }

    function stop() {
      if (rafId) {
        window.cancelAnimationFrame(rafId);
        rafId = null;
      }
    }

    var visibility = null;
    if (typeof IntersectionObserver !== "undefined" && hero) {
      visibility = new IntersectionObserver(function (entries) {
        // Several crossings may be queued: the last one is the current state.
        var last = entries[entries.length - 1];
        isVisible = !!last && last.isIntersecting;
        if (isVisible) start(); else stop();
      }, { threshold: 0.01 });
      visibility.observe(hero);
    }

    function onVisibilityChange() {
      if (document.hidden) stop(); else start();
    }
    document.addEventListener("visibilitychange", onVisibilityChange);

    var resizeTimer = null;
    function onResize() {
      clearTimeout(resizeTimer);
      resizeTimer = setTimeout(function () {
        resize();
        if (reduceMotion) renderFrame(0);
      }, 80);
    }
    window.addEventListener("resize", onResize, { passive: true });

    // The stylesheet can arrive after an instant-nav swap: follow the size the
    // container ends up with. Until it is laid out by the CSS the canvas itself
    // gives it its height, so that size means nothing.
    var sizes = null;
    if (typeof ResizeObserver !== "undefined") {
      sizes = new ResizeObserver(function () {
        if (getComputedStyle(container).position !== "absolute") return;
        var rect = container.getBoundingClientRect();
        if (Math.max(320, rect.width) !== width || Math.max(520, rect.height) !== height) onResize();
      });
      sizes.observe(container);
    }

    container.setAttribute("data-mode", activeMode);
    container.classList.add("is-immersive");
    start();

    // Listeners on the hero itself go with it.
    return function () {
      stop();
      isVisible = false;
      clearTimeout(resizeTimer);
      if (visibility) visibility.disconnect();
      if (sizes) sizes.disconnect();
      window.removeEventListener("scroll", updateScroll);
      window.removeEventListener("resize", onResize);
      document.removeEventListener("visibilitychange", onVisibilityChange);
      if (window.__soliHero === api) window.__soliHero = null;
    };
  }

  sync();
  document.addEventListener("soli:load", sync);
})();
