/*
 * Koi Pond background for Unified JAM Server.
 *
 * Vanilla JS port of the KoiPond scene: five orange and white koi swimming in
 * a sunlit forest pool below a small waterfall, rendered through a 23-colour
 * ordered dither. Attach it with:
 *
 *   <div class="koi-pond" data-koi-pond aria-hidden="true"></div>
 *   <script src="/showcase/koi-pond.js" defer></script>
 *
 * or call `mountKoiPond(element, { speed, pixelSize, dither, interactive, paused })`.
 * The two paintings must be served from /showcase/koi-wide.avif and
 * /showcase/koi-tall.avif.
 */
(function () {
  "use strict";

  const TALL = "/showcase/koi-tall.avif";
  const WIDE = "/showcase/koi-wide.avif";

  // Limited retro palette. Every pixel on screen snaps to one of these colours.
  const PALETTE = [
    "#04140f", "#082a22", "#0b4b3e", "#14654f", "#238a62", "#5aa863", "#a3c97a", "#d8e6a0",
    "#0d5c5c", "#2f9a8c", "#86cdb9", "#d3f1e0",
    "#2a1d10", "#6b4a25", "#a8793a", "#d9b06a",
    "#b8300a", "#f05a14", "#f8975a", "#fbc9a0",
    "#fff1cb", "#ffffff", "#3c3a22",
  ];

  const { sin, cos, PI, hypot, floor, atan2 } = Math;
  const TAU = PI * 2;
  const clamp = (x, a = 0, b = 1) => Math.max(a, Math.min(b, x));
  const frac = (n) => n - floor(n);
  const rand = (i) => frac(sin(i * 123.871 + 65.38) * 13242.28);

  // Closed swim lanes, in pond-space coordinates. Keyframes are about three seconds apart.
  const routes = [
    [
      [-147, -144],
      [33, -86],
      [30, 52],
      [-75, 160],
      [-168, 171],
      [-220, 83],
      [-158, -23],
      [-24, -26],
      [106, -9],
      [191, -106],
      [157, -254],
      [43, -306],
      [-77, -298],
      [-172, -197],
      [-135, -56],
      [-118, 48],
      [-54, 83],
      [31, 29],
      [57, -113],
      [89, -226],
      [21, -307],
      [-102, -297],
      [-187, -244],
      [-201, -181],
    ],
    [
      [107, -174],
      [242, -111],
      [288, -34],
      [261, 19],
      [163, 3],
      [90, -124],
      [35, -206],
      [-29, -200],
      [-52, -105],
      [30, 14],
      [57, 137],
      [-36, 225],
      [-184, 198],
      [-283, 66],
      [-292, -59],
      [-192, -169],
      [-19, -218],
      [141, -213],
      [219, -120],
      [179, -16],
      [31, 49],
      [-79, 0],
      [-98, -94],
      [-15, -221],
    ],
    [
      [-157, 16],
      [-116, -98],
      [-16, -198],
      [152, -204],
      [273, -123],
      [291, -5],
      [196, 131],
      [51, 211],
      [-84, 167],
      [-129, 49],
      [-70, -86],
      [80, -145],
      [182, -101],
      [191, 6],
      [90, 105],
      [-36, 185],
      [-73, 263],
      [-28, 308],
      [83, 305],
      [170, 232],
      [158, 145],
      [57, 97],
      [-98, 119],
      [-184, 75],
    ],
    [
      [132, 82],
      [-36, 117],
      [-179, 141],
      [-257, 89],
      [-241, -13],
      [-123, -76],
      [29, -24],
      [133, 52],
      [123, 177],
      [-9, 274],
      [-116, 211],
      [-200, 120],
      [-157, 6],
      [-37, -110],
      [65, -212],
      [158, -218],
      [226, -126],
      [189, 14],
      [223, 99],
      [274, 109],
      [297, 39],
      [275, -95],
      [176, -144],
      [145, -44],
    ],
    [
      [-30, 245],
      [105, 220],
      [162, 125],
      [103, 2],
      [50, -156],
      [-9, -267],
      [-111, -284],
      [-224, -197],
      [-290, -67],
      [-288, 33],
      [-206, 66],
      [-84, 11],
      [12, -123],
      [117, -189],
      [237, -150],
      [290, -15],
      [245, 135],
      [130, 185],
      [32, 123],
      [-74, 6],
      [-209, 4],
      [-256, 61],
      [-180, 155],
      [-103, 254],
    ],
  ];

  function guide(id, u, wide) {
    const p = routes[id],
      n = p.length,
      i = floor(u),
      t = u - i;
    const a = p[(i + n - 1) % n],
      b = p[(i + n) % n],
      c = p[(i + n + 1) % n],
      d = p[(i + n + 2) % n];
    const axis = (k) =>
      b[k] +
      0.5 *
        t *
        (c[k] -
          a[k] +
          t * (2 * a[k] - 5 * b[k] + 4 * c[k] - d[k] + t * (3 * (b[k] - c[k]) + d[k] - a[k])));
    return wide
      ? [845 + 1.64 * axis(0), 539 + 0.94 * axis(1)]
      : [410 + axis(0) - 0.11 * (hypot(axis(1) - 90, 47) + axis(1) - 90), 1105 + axis(1) * 0.96];
  }

  // Arc-length tables decouple the body from changes in swimming speed.
  const curves = new Map();
  const steps = 48;
  function travel(id, wide) {
    const key = id + (wide ? 5 : 0);
    if (curves.has(key)) return curves.get(key);
    const count = routes[id].length * steps,
      arc = [0],
      heading = [];
    for (let i = 0; i <= count; i++) {
      const a = guide(id, i / steps, wide),
        b = guide(id, (i + 1) / steps, wide);
      const ang = atan2(a[1] - b[1], a[0] - b[0]);
      const prev = heading[i - 1] ?? ang;
      heading.push(prev + atan2(sin(ang - prev), cos(ang - prev)));
      if (i < count) arc.push(arc[i] + hypot(b[1] - a[1], b[0] - a[0]));
    }
    const table = { arc, heading };
    curves.set(key, table);
    return table;
  }

  // Each vertebra aims down the wake, keeping its distance from the previous one.
  // A travelling wave builds towards the caudal fin. The head stays relatively still.
  function spine(id, time, wide) {
    const u = ((time / 3.14) % routes[id].length) + 0.46;
    const scale = [0.82, 1.03, 0.96, 1.06, 0.91][id] * (wide ? 1.13 : 0.95);
    const beat = time * (3.27 + id * 0.13) + 1.49 * id + 0.57 * sin(time * 1.51 + id);
    const effort = 0.76 + 0.24 * sin(0.83 * time + id * 1.77);
    const start = guide(id, u, wide);
    const nodes = [start];
    const { arc, heading } = travel(id, wide);
    const n = arc.length - 1,
      turns = heading[n] - heading[0];
    let m = floor(u * steps),
      lap = 0;
    const startAt = arc[m] + (arc[m + 1] - arc[m]) * frac(u * steps);
    let a = 0;
    for (let j = 0; j < 25; j++) {
      const k = j / 24,
        here = nodes[j];
      const s = startAt - (j * 9.45 + 20) * scale;
      if (s < 0 && !lap) {
        lap = 1;
        m = n - 1;
      }
      const d = s + lap * arc[n];
      while (m > 0 && arc[m] > d) m--;
      const want =
        heading[m] +
        (heading[m + 1] - heading[m]) * clamp((d - arc[m]) / (arc[m + 1] - arc[m])) -
        lap * turns;
      a = j ? a + clamp((want - a) * 0.4, -0.118, 0.118) : want;
      const bend =
        effort * (0.046 + 0.68 * k * k) * sin(beat - 5.6 * k) + 0.075 * k * sin(beat * 2 - 7 * k);
      nodes.push([here[0] + 10 * scale * cos(a + bend), here[1] + 10 * scale * sin(a + bend)]);
    }
    const at = (s, offset = 0) => {
      const j = clamp(floor(s / 10), 0, 24),
        t = s / 10 - j;
      const p = nodes[j],
        q = nodes[j + 1],
        dx = q[0] - p[0],
        dy = q[1] - p[1];
      const prev = nodes[Math.max(j - 1, 0)],
        next = nodes[Math.min(j + 2, 25)];
      const nx = dx + (p[0] - prev[0]) * (1 - t) + (next[0] - q[0]) * t;
      const ny = dy + (p[1] - prev[1]) * (1 - t) + (next[1] - q[1]) * t;
      const r = (scale * offset) / hypot(nx, ny);
      return [p[0] + dx * t - ny * r, p[1] + dy * t + nx * r];
    };
    return { at, beat, scale, id, depth: 0.5 + 0.5 * sin(time * 0.63 + id * 4.5) };
  }

  // Pigment islands. Position along spine, lateral offset, length and width radii.
  const spots = [
    [
      [12, 1, 12, 17],
      [52, -10, 16, 18],
      [69, 16, 9, 10],
      [90, -8, 9, 8],
      [112, 5, 11, 12],
      [136, -7, 7, 5],
      [162, 3, 5, 3],
    ],
    [
      [21, -1, 16, 22],
      [39, 1, 24, 17],
      [63, -6, 28, 24],
      [85, 4, 20, 13],
      [130, 7, 13, 8],
      [169, -3, 7, 5],
    ],
    [
      [16, 0, 17, 20],
      [71, 2, 30, 30],
      [94, -5, 17, 19],
      [135, 6, 11, 12],
      [173, -1, 9, 8],
    ],
    [
      [33, 1, 21, 19],
      [55, -7, 22, 20],
      [65, 9, 30, 16],
      [92, -5, 19, 13],
      [149, 0, 14, 13],
      [171, -3, 14, 8],
    ],
    [
      [22, -5, 18, 22],
      [42, -1, 25, 18],
      [72, 6, 15, 15],
      [98, -16, 9, 5],
      [152, 0, 13, 11],
    ],
  ];

  function koi(c, fish, shadow) {
    const { at, beat, scale, id, depth } = fish;
    c.save();
    c.lineJoin = "round";
    c.lineCap = "round";
    const ink = "#403d24",
      dark = "#003733";
    if (shadow) c.translate(5 + depth * 8, 30 + depth * 21);
    const path = (pts, close = true) => {
      c.beginPath();
      c.moveTo(...at(...pts[0]));
      for (let j = 1; j < pts.length; j++) c.lineTo(...at(...pts[j]));
      if (close) c.closePath();
    };
    const line = (pts, color, width = 1) => {
      path(pts, false);
      c.strokeStyle = color;
      c.lineWidth = scale * width;
      c.stroke();
    };
    const fill = (color, edge, width = 1.35) => {
      c.fillStyle = shadow ? dark : color;
      c.fill();
      if (edge && !shadow) {
        c.strokeStyle = edge;
        c.lineWidth = width * scale;
        c.stroke();
      }
    };
    function fleck(x, y, rx, ry, color) {
      const p = at(x, y),
        q = at(x + 2, y);
      c.beginPath();
      c.ellipse(...p, rx * scale, ry * scale, atan2(q[1] - p[1], q[0] - p[0]), 0, TAU);
      fill(color);
    }
    // Fins are articulated about their bases.
    for (const sign of [-1, 1]) {
      for (const back of [false, true]) {
        const base = back ? 105 : 43,
          off = back ? 14 : 17,
          f = back ? 0.62 : 1;
        const open = 0.85 + 0.16 * sin(beat * 0.82 + sign * 0.42 + base);
        const ray = (s, y) => [
          base + f * (s + y * (1 - open) * 0.78),
          sign * (off + y * f * open),
        ];
        c.beginPath();
        c.moveTo(...at(...ray(0, 0)));
        c.bezierCurveTo(...at(...ray(-7, 15)), ...at(...ray(1, 37)), ...at(...ray(16, 35)));
        c.bezierCurveTo(...at(...ray(27, 34)), ...at(...ray(24, 18)), ...at(...ray(14, -2)));
        c.closePath();
        fill(back ? "#c5c393cf" : "#fff1cbef", "#554926df", 1.3);
        if (!shadow) {
          for (let j = 0; j < 5; j++)
            line(
              [ray(3 + j * 1.9, 3), ray(2 + j * 3, 17), ray(4 + j * 4, 28 + 4 * sin(j * 0.8))],
              "#8d753873",
              0.95,
            );
          line([ray(0, 6), ray(1, 21), ray(6, 29)], "#fffde0", 1.85);
          if (!back && id % 2) fleck(...ray(7, 17), 2.45, 1.65, "#df6029bb");
        }
      }
    }
    // Forked fan tail with individual rays and a transparent trailing edge.
    c.beginPath();
    c.moveTo(...at(173, -5));
    c.bezierCurveTo(...at(200, -6), ...at(217, -24), ...at(241, -21));
    c.bezierCurveTo(...at(234, -13), ...at(218, -9), ...at(216, 0));
    c.bezierCurveTo(...at(220, 6), ...at(235, 13), ...at(239, 21));
    c.bezierCurveTo(...at(217, 23), ...at(194, 5), ...at(173, 5));
    c.closePath();
    fill("#f5e5b4d9", "#4c432bdd");
    if (!shadow)
      for (const s of [-1, 1]) {
        for (let j = 0; j < 5; j++)
          line(
            [
              [179, 3 * s],
              [202, (3 + j * 1.42) * s],
              [215 + j * 4.7, (2 + j * 4.1) * s],
            ],
            j % 2 ? "#fffce1bd" : "#84633785",
            1.1,
          );
        line(
          [
            [204, 10 * s],
            [220, 16 * s],
            [233, 19 * s],
          ],
          "#fff9dbb8",
          1.65,
        );
      }
    // Interpolated body half-width from lips to tail base.
    const widths = [
      2, 14.2, 19, 21.7, 24, 25.4, 26.1, 26, 25.1, 23.6, 21.7, 19.5, 17.2, 14.5, 12, 9.6, 7.6, 6.1,
      5.6, 5.75, 5,
    ];
    const width = (x) => {
      const j = Math.min(19, floor(x / 10)),
        r = x / 10 - j;
      return j === 0 ? 2 + 12.2 * Math.sqrt(r) : widths[j] + (widths[j + 1] - widths[j]) * r;
    };
    const rim = [];
    for (let i = 0; i <= 196; i += 2) rim.push([i, width(i)]);
    for (let i = 196; i >= 0; i -= 2) rim.push([i, -width(i)]);
    path(rim);
    fill("#fff7df", ink, 1.38);
    if (shadow) {
      c.restore();
      return;
    }
    c.save();
    c.clip();
    // Broken edges keep the markings irregular even on a tight turn.
    spots[id].forEach(([x, y, rx, ry], k) => {
      const dots = [];
      for (let j = 0; j < 42; j++) {
        const a = (TAU * j) / 42,
          r = 0.88 + 0.17 * rand(27 * k + j + id) + 0.14 * sin(a * 3 + k) + 0.08 * sin(7 * a);
        dots.push([x + rx * cos(a) * r, y + ry * sin(a) * r]);
      }
      path(dots);
      fill(["#ef5019", "#fa5914", "#f3520e", "#ed460a", "#e64b0b"][id], "#c33f0e", 0.87);
      for (let j = 0; j < 8; j++) {
        const p = dots[(j * 5 + k) % 42];
        fleck(...p, 1.1 + rand(j * k) * 2.8, 1.2 + rand(j) * 1.6, j % 3 ? "#f35310b5" : "#f99b5294");
      }
    });
    // Cel shadows and the narrow reflected light along each flank.
    const shade = 1;
    function flank(side, amount, color) {
      const strip = [];
      for (let i = 0; i <= 196; i += 4)
        strip.push([i, side * width(i) * (amount + 0.045 * sin(i * 0.32) + 0.07 * sin(i * 0.081))]);
      for (let i = 196; i >= 0; i -= 4) strip.push([i, side * (width(i) + 6)]);
      path(strip);
      fill(color);
    }
    flank(-shade, 0.83, "#d1903e42");
    flank(shade, 0.52, "#7b682d4f");
    flank(shade, 0.78, "#3b412a61");
    flank(-shade, 0.93, "#5a442660");
    for (let i = 0; i < 122; i++) {
      const x = 37 + rand(i * 3 + id) * 150,
        y = (rand(i * 9.2 + 2) - 0.5) * width(x) * 2;
      const r = 0.7 + 2.4 * rand(i * 5.9);
      if (i % 4 === 0)
        line(
          [
            [x, y - 2],
            [x + r, y - 0.4],
            [x + 0.3, y + 1.9],
          ],
          "#7736063e",
          0.85,
        );
      else fleck(x, y, r, r * 0.65, i % 3 ? "#fff9cc55" : "#70461b30");
    }
    for (let j = 0; j < 19; j++) {
      const x = 13 + rand(j + id) * 144;
      fleck(
        x,
        -shade * width(x) * (0.15 + 0.4 * rand(j * 0.37)),
        0.9 + rand(j * 1.2) * 4,
        0.4 + rand(j) * 1.5,
        "#ffffeb9e",
      );
    }
    // The folded dorsal fin follows the curved back.
    path([
      [63, 0],
      [86, -3],
      [111, -4],
      [148, -1],
      [152, 2],
      [115, 1],
      [93, 2],
    ]);
    fill("#fef0be90", "#9f69356b", 0.9);
    line(
      [
        [68, 0],
        [92, -2],
        [114, -2],
        [137, -1],
      ],
      "#ffffecad",
      1.5,
    );
    c.restore();
    fleck(196, 0, 6, 4.95, "#e7dab1d7");
    for (const s of [-1, 1]) {
      line(
        [
          [32, 13 * s],
          [38, 17 * s],
          [40, 22 * s],
        ],
        "#704723a1",
        1.1,
      );
      fleck(20, 17 * s, 4.8, 2.7, "#5e4223");
      fleck(20, 17 * s, 3.5, 2.2, "#ecb75c");
      fleck(19.6, 17.7 * s, 2.6, 1.8, "#181f18");
      fleck(18.7, 17.2 * s, 0.91, 0.89, "#fff");
      line(
        [
          [4, 8 * s],
          [4.1, 11 * s],
          [8, 14 * s],
        ],
        "#694225c4",
        0.94,
      );
      fleck(10, 6 * s, 1.28, 0.85, "#9d653c");
    }
    line(
      [
        [3, -7],
        [1.6, -2],
        [1.7, 3],
        [3, 7],
      ],
      "#974524",
      1.55,
    );
    line(
      [
        [4, -6],
        [3, 0],
        [4, 6],
      ],
      "#ffdc9c",
      1.5,
    );
    c.restore();
  }

  // The red channel marks open water and the green channel marks the two falls.
  // Coordinates line up with the two paintings at their native resolutions.
  function bank(wide) {
    return new Path2D(
      wide
        ? "M 0 535 L 36 479 98 434 203 385 299 348 318 300 359 275 438 267 475 221 480 195 610 176 741 142 890 98 1002 123 1163 152 1367 185 1505 244 1571 317 1495 392 1539 407 1615 406 1544 474 1602 536 1645 543 1574 585 1614 668 1672 679 1618 737 1490 787 1434 868 1271 941 436 941 306 859 216 835 40 733 0 633 Z"
        : "M 0 1164 L 0 850 88 815 152 701 232 632 346 548 397 455 384 427 466 388 452 351 356 326 404 295 519 232 605 305 674 442 724 516 610 645 712 660 820 664 787 737 708 813 736 891 774 949 860 973 806 1043 839 1116 879 1193 941 1278 793 1275 715 1332 674 1417 546 1486 480 1504 442 1623 384 1672 243 1577 100 1540 142 1450 197 1360 167 1299 Z",
    );
  }

  function zones(wide, w, h) {
    const layer = document.createElement("canvas");
    layer.width = w;
    layer.height = h;
    const c = layer.getContext("2d");
    c.fillStyle = "#000";
    c.fillRect(0, 0, w, h);
    c.fillStyle = "#f00";
    c.fill(bank(wide));
    c.fillStyle = "#0f0";
    c.fill(
      new Path2D(
        wide
          ? "M317 78 Q425 76 450 149 L478 229 431 271 375 269 Q367 191 342 172 L367 153Z M279 111 L295 125 310 199 292 199Z"
          : "M275 112 Q420 121 459 224 L478 278 431 322 368 320 Q366 242 327 204 L352 186Z M248 149 L265 157 292 233 271 233Z",
      ),
    );
    const soft = document.createElement("canvas");
    soft.width = w;
    soft.height = h;
    const b = soft.getContext("2d");
    b.filter = "blur(7px)";
    b.drawImage(layer, 0, 0);
    return soft;
  }

  // Composite the painting and the skinned fish through the same moving surface.
  // All texture coordinates use a top-left origin.
  const hex = (h) => [1, 3, 5].map((i) => parseInt(h.slice(i, i + 2), 16) / 255);
  const vertex = `
attribute vec2 p;
varying vec2 uv;
void main(){uv=vec2(p.x,-p.y)*0.5+0.5;gl_Position=vec4(p,0.0,1.0);}
`;
  const fragment = `
precision highp float;
uniform sampler2D garden, zonesMap, life;
uniform vec2 size, impact, res;
uniform vec4 ripple[6];
uniform vec3 pal[${PALETTE.length}];
uniform float t, px, spread;
float bayer2(vec2 a){a=floor(a);return fract(a.x*.5+a.y*a.y*.75);}
float bayer4(vec2 a){return bayer2(.5*a)*.25+bayer2(a);}
float bayer8(vec2 a){return bayer4(.5*a)*.25+bayer2(a);}
void main(){
  // Snap every sample to the centre of its chunky pixel.
  vec2 cell=floor(gl_FragCoord.xy/px);
  vec2 sc=(cell+.5)*px;
  vec2 uv=vec2(sc.x/res.x,1.-sc.y/res.y);
  vec2 p=uv*size;
  vec2 mask=texture2D(zonesMap,uv).rg;
  float wet=mask.r;
  float fall=mask.g;
  vec2 q=p*vec2(.025,.039);
  float flow=sin(q.y*.67+q.x*.46+t*.8)+sin(q.x*1.25-q.y*.8-t*.69);
  vec2 wave=vec2(sin(q.y*1.45+flow+t*1.22)+.65*sin(q.x*2.2+q.y+t*.66),
                 cos(q.x*.99+flow*.5-t*.56)+.54*sin(q.y*1.82-q.x*.85+t*1.43));
  float folds=sin(q.y*3.4+2.0*flow+q.x-t*2.1);
  wave+=.24*vec2(folds,sin(flow+q.x*3.9+q.y*2.7+t));
  vec2 press=vec2(0.);
  float rim=0.;
  for(int i=0;i<6;i++){
    vec4 r=ripple[i];
    if(r.w>0.){
      vec2 delta=(p-r.xy)*vec2(1.,1.24);
      float d=length(delta);
      float k=d-145.*r.z*r.w;
      float env=max(0.,1.-abs(k+14.)/34.)*max(0.,1.-r.z*.5);
      press+=delta/(1.+d)*sin(k*.37)*env*6.0;
      rim+=env*max(0.,cos(k*.37))*.18;
    }
  }
  float pool=1.-smoothstep(10.,195.,length((p-impact)*vec2(1.,1.87)));
  float rush=sin(length((p-impact)*vec2(1.,1.87))*.22-t*6.+flow*.76)*pool;
  vec2 glass=(wave*2.75+press+vec2(rush,rush*2.))*wet;
  float streams=sin(p.x*.57-p.y*.135+sin(.176*p.x)+t*1.2);
  float sheet=sin(p.y*.14-t*14.+streams+sin(p.x*.2));
  vec2 cascade=vec2(sin(p.y*.18-t*18.+streams)+streams*.68,4.8*sheet+3.*sin(p.y*.073-t*7.+streams));
  vec3 raw=texture2D(garden,uv).rgb;
  float leaf=smoothstep(.006,.12,raw.g-raw.b)*(1.-wet)*(1.-fall);
  vec2 breeze=leaf*vec2(1.38*sin(t*.88+q.y*.38)+.49*flow,.96*cos(q.x*.63+t*.86));
  vec3 rock=texture2D(garden,uv+(breeze+cascade*fall+glass)/size).rgb;
  rock+=(sheet*.08+.045*streams)*fall+(.025*rush+.015*flow)*wet;
  rock*=1.+.038*leaf*flow;
  vec4 fish=texture2D(life,uv+(glass*.37+.26*wave*wet)/size);
  vec3 color=mix(rock,fish.rgb,fish.a);
  float glint=sin(q.x*1.8+.65*flow+t*.57)+sin(q.y*2.14+wave.x*.68-t*.52)+.52*cos(q.x*.68-q.y*1.34+t*.64);
  float lace=pow(max(0.,1.-abs(glint)*5.9),2.);
  float light=.5+.5*sin(q.x*.63+q.y*.56+t*.91);
  color+=vec3(.79,1.,.89)*wet*(rim+lace*light*(.054+fish.a*.069)+.007*folds);
  // Ordered Bayer dither, then snap to the nearest palette colour.
  vec3 d=color+(bayer8(cell)-.5)*spread;
  vec3 pick=pal[0];
  float best=1e9;
  for(int i=0;i<${PALETTE.length};i++){
    vec3 e=d-pal[i];
    float dist=dot(e*e,vec3(.3,.59,.11));
    if(dist<best){best=dist;pick=pal[i];}
  }
  gl_FragColor=vec4(pick,1.);
}`;

  function surface(canvas) {
    const gl = canvas.getContext("webgl", {
      alpha: false,
      antialias: false,
      depth: false,
      preserveDrawingBuffer: false,
    });
    if (!gl) return null;
    const program = gl.createProgram();
    for (const [type, src] of [
      [gl.VERTEX_SHADER, vertex],
      [gl.FRAGMENT_SHADER, fragment],
    ]) {
      const s = gl.createShader(type);
      gl.shaderSource(s, src);
      gl.compileShader(s);
      if (!gl.getShaderParameter(s, gl.COMPILE_STATUS))
        throw new Error(gl.getShaderInfoLog(s) ?? "Shader error");
      gl.attachShader(program, s);
      gl.deleteShader(s);
    }
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS))
      throw new Error(gl.getProgramInfoLog(program) ?? "Link error");
    gl.useProgram(program);
    const buffer = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    const pos = gl.getAttribLocation(program, "p");
    gl.enableVertexAttribArray(pos);
    gl.vertexAttribPointer(pos, 2, gl.FLOAT, false, 0, 0);
    const loc = (name) => gl.getUniformLocation(program, name);
    const textures = ["garden", "zonesMap", "life"].map((name, i) => {
      const tex = gl.createTexture();
      gl.uniform1i(loc(name), i);
      gl.activeTexture(gl.TEXTURE0 + i);
      gl.bindTexture(gl.TEXTURE_2D, tex);
      for (const key of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER])
        gl.texParameteri(gl.TEXTURE_2D, key, gl.LINEAR);
      for (const key of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T])
        gl.texParameteri(gl.TEXTURE_2D, key, gl.CLAMP_TO_EDGE);
      return tex;
    });
    const upload = (i, source) => {
      gl.activeTexture(gl.TEXTURE0 + i);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source);
    };
    gl.uniform3fv(loc("pal[0]"), new Float32Array(PALETTE.flatMap(hex)));
    const clock = loc("t"),
      ripples = loc("ripple[0]"),
      data = new Float32Array(24);
    return {
      setup(img, wide, hit) {
        const w = img.naturalWidth,
          h = img.naturalHeight;
        gl.uniform2f(loc("size"), w, h);
        gl.uniform2f(loc("impact"), ...hit);
        upload(0, img);
        upload(1, zones(wide, w, h));
      },
      render(foreground, time, rings, px, spread) {
        gl.viewport(0, 0, canvas.width, canvas.height);
        gl.uniform2f(loc("res"), canvas.width, canvas.height);
        gl.uniform1f(loc("px"), px);
        gl.uniform1f(loc("spread"), spread);
        upload(2, foreground);
        data.fill(0);
        rings.forEach((r, i) => data.set([r.x, r.y, time - r.start, r.size], i * 4));
        gl.uniform4fv(ripples, data);
        gl.uniform1f(clock, time);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
      },
      dispose() {
        textures.forEach((tex) => gl.deleteTexture(tex));
        gl.deleteBuffer(buffer);
        gl.deleteProgram(program);
      },
    };
  }

  function spray(c, t, wide, hit) {
    c.save();
    c.lineCap = "round";
    // Accelerating flecks of whitewater along quadratic streamlines.
    const runs = wide
      ? [
          [361, 94, 411, 131, 422, 255],
          [395, 106, 451, 168, 454, 225],
          [354, 175, 383, 219, 389, 264],
          [286, 119, 296, 137, 302, 196],
        ]
      : [
          [335, 158, 395, 189, 405, 304],
          [389, 164, 448, 202, 456, 277],
          [336, 208, 380, 251, 383, 315],
          [254, 146, 273, 188, 282, 232],
        ];
    for (let i = 0; i < 85; i++) {
      const stream = i % 4,
        [x, y, m, n, u, v] = runs[stream];
      const f = frac(t * (0.71 + 0.85 * rand(i)) + rand(i * 7.82));
      const off = (rand(i * 7.2) - 0.5) * (stream === 3 ? 7 : 35);
      const pos = (s) => [
        (1 - s) ** 2 * x + 2 * (1 - s) * s * m + s * s * u + off + 0.96 * sin(32 * s + i + t * 2),
        (1 - s) ** 2 * y + 2 * (1 - s) * s * n + s * s * v,
      ];
      const a = f * (0.52 + 0.48 * f);
      c.beginPath();
      c.moveTo(...pos(a));
      c.lineTo(...pos(a + 0.018 + 0.085 * rand(i * 3)));
      c.lineWidth = 0.65 + 2.1 * rand(i * 0.72);
      c.strokeStyle = "#eaffff";
      c.globalAlpha = (0.14 + 0.57 * rand(i * 9)) * sin(f * PI);
      c.stroke();
    }
    const [hx, hy] = hit;
    for (let i = 0; i < 110; i++) {
      const k = frac(rand(i * 18.23) + t * (0.9 + rand(i * 8.35) * 1.75));
      const side = i % 5 === 0;
      const x =
        hx + (side ? 56 : 0) + (rand(i * 31) - 0.5) * (side ? 70 : 88) + k * (rand(i * 8) - 0.5) * 58;
      const y =
        hy -
        (side ? 34 : 0) +
        (rand(i * 13) - 0.5) * 15 -
        4 * k * (1 - k) * (4 + rand(i * 4) * 20) +
        k * 12;
      const r = 1 + rand(i * 5.2) ** 3 * 5;
      c.fillStyle = "#f6ffff";
      c.globalAlpha = (side ? 0.41 : 0.79) * sin(k * PI);
      c.beginPath();
      c.ellipse(x, y, r * (0.9 + k * 1.3), r * 0.74, 0, 0, TAU);
      c.fill();
    }
    c.restore();
  }

  function ringsAndLight(c, time, hit, fish, rings, water, w, h) {
    c.save();
    c.clip(water);
    c.lineCap = "round";
    c.strokeStyle = "#e4ffef";
    function arc(x, y, r, a, b, squash, opacity, width) {
      c.globalAlpha = clamp(opacity);
      c.lineWidth = width;
      c.beginPath();
      c.ellipse(x, y, r, r * squash, 0, a, b);
      c.stroke();
    }
    for (let i = 0; i < 5; i++) {
      const u = frac(time * 0.38 + i / 5);
      for (let j = 0; j < 10; j++) {
        const a = j * 0.628 + 0.14 * sin(time + 1.23 * i + j);
        arc(
          ...hit,
          39 + 146 * u + 3 * sin(j * 3 + u * 12),
          a,
          a + 0.34 + 0.23 * cos(j + i),
          0.44,
          (1 - u) ** 2 * 0.52,
          1.3 + rand(j) * 1.8,
        );
      }
    }
    for (const r of rings)
      for (let i = 0; i < 3; i++) {
        const age = time - r.start - i * 0.119;
        if (age <= 0) continue;
        for (let k = 0; k < 5; k++) {
          const a = (k * TAU) / 5 + 0.23 * sin(i + time + k);
          arc(
            r.x,
            r.y,
            2 + 145 * age * r.size,
            a,
            a + 1.18,
            0.806,
            (0.61 - 0.12 * i) * clamp(1 - age / 1.76) ** 2,
            1.66 + 0.62 * sin(k + age * 6),
          );
        }
      }
    for (const f of fish) {
      const [x, y] = f.at(18),
        [bx, by] = f.at(52);
      const a = atan2(y - by, x - bx);
      for (let j = 0; j < 2; j++) {
        const phase = frac(time * 0.71 + f.id * 0.38 + j * 0.5);
        const r = (28 + phase * 24) * f.scale;
        for (const sign of [-1, 1]) {
          const b = a + sign * 0.85;
          arc(x, y, r, b - 0.43, b + 0.43, 0.91, 0.21 * sin(phase * PI), 1.36);
        }
      }
    }
    c.fillStyle = "#fffce0";
    for (let i = 0; i < 145; i++) {
      const x = rand(i * 1.98) * w + 8 * sin(time * 0.6 + i),
        y = rand(i * 2.143) * h + 5 * cos(time * 0.5 + i * 2);
      const glint = Math.pow(Math.max(0, sin(time * (0.74 + rand(i * 7)) + i * 3.4)), 14);
      if (glint < 0.04) continue;
      const r = (1 + rand(i * 3) * 3) * glint;
      c.globalAlpha = 0.82 * glint;
      c.beginPath();
      c.ellipse(x, y, r, r * 0.46, -0.3, 0, TAU);
      c.fill();
      if (i % 3 === 0) {
        c.beginPath();
        c.ellipse(x, y, r * 0.29, r * 1.58, -0.2, 0, TAU);
        c.fill();
      }
    }
    c.restore();
  }

  function paint(c, shade, wide, time, rings, water, hit) {
    const w = wide ? 1672 : 941,
      h = wide ? 941 : 1672;
    const fish = routes.map((_, i) => spine(i, time, wide));
    c.save();
    c.clearRect(0, 0, w, h);
    shade.clearRect(0, 0, w, h);
    for (const f of fish) koi(shade, f, true);
    c.save();
    c.clip(water);
    c.globalAlpha = 0.57;
    c.drawImage(shade.canvas, 0, 0, w, h);
    for (const f of fish) {
      c.globalAlpha = 0.966 - f.depth * 0.084;
      koi(c, f, false);
    }
    c.restore();
    spray(c, time, wide, hit);
    ringsAndLight(c, time, hit, fish, rings, water, w, h);
    c.restore();
  }

  function mountKoiPond(root, options = {}) {
    if (!root) return () => {};
    const settings = {
      speed: options.speed ?? 1,
      paused: options.paused ?? false,
      interactive: options.interactive ?? true,
      respectReducedMotion: options.respectReducedMotion ?? true,
      pixelSize: options.pixelSize ?? 4,
      dither: options.dither ?? 1,
    };

    const output = document.createElement("canvas"),
      overlay = document.createElement("canvas"),
      shade = document.createElement("canvas");
    const c = overlay.getContext("2d"),
      shadow = shade.getContext("2d");
    let gpu = null;
    try {
      gpu = surface(output);
    } catch {
      /* Canvas 2D still animates the entire school. */
    }
    const display = gpu ? output : overlay;
    display.style.cssText = "position:absolute;display:block;pointer-events:none";
    root.appendChild(display);
    const reduce = window.matchMedia("(prefers-reduced-motion: reduce)");
    let frame = 0,
      previous = 0,
      time = 0,
      visible = true,
      disposed = false;
    let wide = false,
      water,
      hit = [0, 0],
      img;
    let w = 941,
      h = 1672,
      rings = [];
    const pictures = [];
    const moving = () =>
      !settings.paused &&
      settings.speed > 0 &&
      !(settings.respectReducedMotion && reduce.matches);
    const render = (now) => {
      frame = 0;
      if (disposed || !img || !visible || document.hidden) return;
      const play = moving();
      if (play && previous)
        time += clamp((now - previous) / 1000, 0, 0.06) * Math.min(5, settings.speed);
      previous = play ? now : 0;
      rings = rings.filter((r) => time - r.start < 2);
      paint(c, shadow, wide, time, rings, water, hit);
      const shown = parseFloat(display.style.width) || output.width;
      const cell = Math.max(1, Math.round((settings.pixelSize * output.width) / shown));
      gpu?.render(overlay, time, rings, cell, 0.28 * settings.dither);
      if (play) frame = requestAnimationFrame(render);
    };
    function refresh() {
      previous = 0;
      if (!frame && !disposed) frame = requestAnimationFrame(render);
    }
    function layout() {
      if (disposed) return;
      const width = root.clientWidth,
        height = root.clientHeight;
      if (!height || !width) return;
      const wanted = width / height >= 0.965;
      const key = Number(wanted);
      if (!pictures[key]) {
        const picture = new Image();
        pictures[key] = picture;
        picture.onload = layout;
        picture.src = wanted ? WIDE : TALL;
      }
      const chosen = pictures[key];
      if (!chosen.naturalWidth) return;
      if (chosen !== img) {
        img = chosen;
        wide = wanted;
        water = bank(wide);
        rings = [];
        hit = wide ? [401, 270] : [396, 320];
        w = img.naturalWidth;
        h = img.naturalHeight;
        gpu?.setup(img, wide, hit);
        if (!gpu) {
          display.style.backgroundImage = 'url("' + img.src + '")';
          display.style.backgroundSize = "100% 100%";
        }
      }
      // Keep the pool in frame on square tablets and tall phones.
      const scale = Math.max(width / w, height / h);
      const cw = scale * w,
        ch = scale * h;
      const left = (width - cw) * (wide ? 0.445 : 0.46),
        top = (height - ch) * (wide ? 0.56 : 0.48);
      Object.assign(display.style, {
        width: cw + "px",
        height: ch + "px",
        left: left + "px",
        top: top + "px",
      });
      const density = Math.min(1.35, scale * Math.min(2, window.devicePixelRatio || 1));
      const rw = Math.max(1, Math.round(w * density)),
        rh = Math.max(1, Math.round(h * density));
      for (const layer of [overlay, output, shade]) {
        if (layer.width !== rw || layer.height !== rh) {
          layer.width = rw;
          layer.height = rh;
        }
      }
      c.setTransform(rw / w, 0, 0, rh / h, 0, 0);
      shadow.setTransform(rw / w, 0, 0, rh / h, 0, 0);
      refresh();
    }
    function touch(e) {
      if (!img || !settings.interactive || !moving()) return;
      const b = display.getBoundingClientRect(),
        x = ((e.clientX - b.left) * w) / b.width,
        y = ((e.clientY - b.top) * h) / b.height;
      if (!c.isPointInPath(water, (x * c.canvas.width) / w, (y * c.canvas.height) / h)) return;
      rings.push({ x, y, start: time, size: 0.91 + 0.23 * Math.random() });
      if (rings.length > 6) rings.shift();
    }
    function lost(e) {
      e.preventDefault();
      gpu = null;
    }
    function restore() {
      gpu = surface(output);
      if (gpu && img) gpu.setup(img, wide, hit);
      refresh();
    }
    const resize = new ResizeObserver(layout);
    const observe = new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting;
      refresh();
    });
    resize.observe(root);
    observe.observe(root);
    // The pond sits behind the page content, so catch pointer presses on the
    // window and let clicks on controls ripple the water behind them.
    window.addEventListener("pointerdown", touch, { passive: true });
    document.addEventListener("visibilitychange", refresh);
    reduce.addEventListener("change", refresh);
    output.addEventListener("webglcontextlost", lost);
    output.addEventListener("webglcontextrestored", restore);
    layout();
    return () => {
      disposed = true;
      cancelAnimationFrame(frame);
      resize.disconnect();
      observe.disconnect();
      window.removeEventListener("pointerdown", touch);
      document.removeEventListener("visibilitychange", refresh);
      reduce.removeEventListener("change", refresh);
      output.removeEventListener("webglcontextlost", lost);
      output.removeEventListener("webglcontextrestored", restore);
      pictures.forEach((p) => {
        p.onload = null;
      });
      gpu?.dispose();
      display.remove();
    };
  }

  function autoMount() {
    // Phones and other touch-first devices get the static background: the
    // live pond is too heavy for mobile GPUs and drains batteries.
    if (window.matchMedia("(pointer: coarse)").matches) return;
    document.querySelectorAll("[data-koi-pond]").forEach((root) => {
      if (root.__koiMounted) return;
      root.__koiMounted = true;
      mountKoiPond(root, {
        speed: parseFloat(root.dataset.speed || "1"),
        pixelSize: parseFloat(root.dataset.pixelSize || "4"),
        dither: parseFloat(root.dataset.dither || "1"),
        interactive: root.dataset.interactive !== "false",
        paused: root.dataset.paused === "true",
      });
    });
  }

  window.mountKoiPond = mountKoiPond;
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", autoMount, { once: true });
  } else {
    autoMount();
  }
})();
