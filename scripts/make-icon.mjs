// 生成应用图标：assets/icon.png（1024，窗口/任务栏用）与 assets/icon.ico（16–256 多尺寸，
// exe 资源与安装包用）。
//
// 纯 Node、零依赖：每个尺寸都从矢量形状单独渲染（4×4 / 3×3 / 2×2 超采样），
// 16px 不是把 1024 缩下来的糊图，而是重新算的干净边。
//
// 造型：墨绿圆角方块 + 白色折纸小船（双帆有折痕、船身镂空钥匙孔）+ 两道水波。
// 「小舟」是名字，「钥匙孔」是它干的事：东西都在船上，钥匙只在你手里。
//
//   node scripts/make-icon.mjs            # 写 assets/icon.png + assets/icon.ico
//   node scripts/make-icon.mjs --sheet x.png   # 另出一张多尺寸预览图（调试用）

import zlib from "node:zlib";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

// ─────────────────────────── 设计稿坐标（1024 见方） ───────────────────────────

const U = 1024;
const TILE = { x: 12, y: 12, w: 1000, h: 1000, r: 226 };
const TILE_IN = { x: 16, y: 16, w: 992, h: 992, r: 222 };

// 折痕线：两张帆共用这条竖边，右帆比左帆矮一点，像真的折过
const CREASE = 506;
const SAIL_L = [[506, 196], [250, 520], [506, 520]];
const SAIL_R = [[506, 240], [506, 520], [762, 520]];

// 船身：上沿平、两舷收到底部一点，底部带圆弧
const HULL_TOP = 536;
const HULL = [
  [186, HULL_TOP],
  [826, HULL_TOP],
  ...cubic([826, HULL_TOP], [812, 630], [668, 734], [506, 736], 28),
  ...cubic([506, 736], [344, 734], [200, 630], [186, HULL_TOP], 28),
];

// 钥匙孔：圆头 + 向下收窄的槽
const KEY_C = [506, 628];
const KEY_R = 29;
const KEY_SLOT = { y: 636, len: 70, halfW: 17 };

// 水波：两道，第二道短一点、偏青
const WAVES = [
  { x0: 226, x1: 786, base: 804, amp: 15, lambda: 224, th: 20, color: [255, 255, 255], alpha: 0.55 },
  { x0: 322, x1: 690, base: 862, amp: 11, lambda: 184, th: 16, color: [166, 227, 203], alpha: 0.9 },
];

// 品牌色（和 theme.rs 的 --accent 一致）
const GREEN_TOP = hex("#177D63");
const GREEN_MID = hex("#0F6E56");
const GREEN_BOT = hex("#08473A");

// ─────────────────────────── 小工具 ───────────────────────────

function hex(s) {
  return [parseInt(s.slice(1, 3), 16), parseInt(s.slice(3, 5), 16), parseInt(s.slice(5, 7), 16)];
}
function clamp(v, a, b) {
  return v < a ? a : v > b ? b : v;
}
function mix(a, b, t) {
  return [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
}
function cubic(p0, p1, p2, p3, n) {
  const out = [];
  for (let i = 1; i <= n; i++) {
    const t = i / n;
    const u = 1 - t;
    out.push([
      u * u * u * p0[0] + 3 * u * u * t * p1[0] + 3 * u * t * t * p2[0] + t * t * t * p3[0],
      u * u * u * p0[1] + 3 * u * u * t * p1[1] + 3 * u * t * t * p2[1] + t * t * t * p3[1],
    ]);
  }
  return out;
}

function insideRoundedRect(px, py, r) {
  const cx = clamp(px, r.x + r.r, r.x + r.w - r.r);
  const cy = clamp(py, r.y + r.r, r.y + r.h - r.r);
  return Math.hypot(px - cx, py - cy) <= r.r;
}
function insideCircle(px, py, cx, cy, rad) {
  return Math.hypot(px - cx, py - cy) <= rad;
}
function insideTri(px, py, tri) {
  const [a, b, c] = tri;
  const s = (p, q) => (px - q[0]) * (p[1] - q[1]) - (p[0] - q[0]) * (py - q[1]);
  const d1 = s(a, b);
  const d2 = s(b, c);
  const d3 = s(c, a);
  const neg = d1 < 0 || d2 < 0 || d3 < 0;
  const pos = d1 > 0 || d2 > 0 || d3 > 0;
  return !(neg && pos);
}
function insidePoly(px, py, pts) {
  let inside = false;
  for (let i = 0, j = pts.length - 1; i < pts.length; j = i++) {
    const [xi, yi] = pts[i];
    const [xj, yj] = pts[j];
    if (yi > py !== yj > py && px < ((xj - xi) * (py - yi)) / (yj - yi) + xi) {
      inside = !inside;
    }
  }
  return inside;
}
function bbox(pts) {
  let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
  for (const [x, y] of pts) {
    x0 = Math.min(x0, x); y0 = Math.min(y0, y);
    x1 = Math.max(x1, x); y1 = Math.max(y1, y);
  }
  return { x0, y0, x1, y1 };
}
const HULL_BB = bbox(HULL);
const inBox = (px, py, b) => px >= b.x0 && px <= b.x1 && py >= b.y0 && py <= b.y1;

function insideKeyhole(px, py) {
  if (insideCircle(px, py, KEY_C[0], KEY_C[1], KEY_R)) return true;
  return insideRoundedRect(px, py, {
    x: KEY_C[0] - KEY_SLOT.halfW,
    y: KEY_SLOT.y,
    w: KEY_SLOT.halfW * 2,
    h: KEY_SLOT.len,
    r: KEY_SLOT.halfW,
  });
}

// ─────────────────────────── 底色 ───────────────────────────

function tileColor(px, py) {
  // 左上 → 右下的三停渐变
  const t = clamp(((px - 40) * 0.5 + (py - 10) * 0.5) / 1000, 0, 1);
  let c = t < 0.45 ? mix(GREEN_TOP, GREEN_MID, t / 0.45) : mix(GREEN_MID, GREEN_BOT, (t - 0.45) / 0.55);

  // 左上柔光：让方块有点纸面/玻璃的起伏，不是死平涂
  const d = Math.hypot(px - 320, py - 170) / 660;
  const glow = Math.max(0, 1 - d);
  c = mix(c, [255, 255, 255], 0.1 * glow * glow);

  // 底部内阴影：压住下缘，图标才有厚度
  if (py > 700) {
    const s = (py - 700) / 324;
    c = mix(c, [0, 0, 0], 0.16 * s * s);
  }

  // 一圈极淡的内描边（只在最外 4px）
  if (insideRoundedRect(px, py, TILE) && !insideRoundedRect(px, py, TILE_IN)) {
    c = mix(c, [255, 255, 255], 0.14);
  }
  return c;
}

// ─────────────────────────── 单个采样点 ───────────────────────────

// 每个尺寸一套“光学修正”：图标不是缩略图，16px 要单独排版。
// - gap：帆和船身之间的缝，小尺寸下换算成设计单位会小于半像素，必须撑开
// - waves / keyScale：16–20px 放不下水波和钥匙孔，硬塞只会变成脏点
function profile(size) {
  return {
    ss: size <= 64 ? 4 : size <= 256 ? 3 : 2,
    zoom: size <= 24 ? 1.15 : 1,
    gap: Math.max(16, (U / size) * 0.85),
    waves: size < 24 ? 0 : size < 40 ? 1 : 2,
    keyScale: size < 24 ? 0 : size < 48 ? 1.4 : size < 96 ? 1.15 : 1,
  };
}

function sailsFor(p) {
  const base = HULL_TOP - p.gap;
  const left = [SAIL_L[0], [SAIL_L[1][0], base], [CREASE, base]];
  const right = [SAIL_R[0], [CREASE, base], [SAIL_R[2][0], base]];
  return { left, right, leftBB: bbox(left), rightBB: bbox(right) };
}

function sample(px, py, p, sails) {
  if (!insideRoundedRect(px, py, TILE)) return [0, 0, 0, 0];

  let c = tileColor(px, py);

  for (let i = 0; i < p.waves; i++) {
    const w = WAVES[i];
    const capL = [w.x0, w.base];
    const capR = [w.x1, w.base + w.amp * Math.sin(((w.x1 - w.x0) / w.lambda) * Math.PI * 2)];
    let hit = false;
    if (px < w.x0) hit = Math.hypot(px - capL[0], py - capL[1]) <= w.th / 2;
    else if (px > w.x1) hit = Math.hypot(px - capR[0], py - capR[1]) <= w.th / 2;
    else {
      const yc = w.base + w.amp * Math.sin(((px - w.x0) / w.lambda) * Math.PI * 2);
      hit = Math.abs(py - yc) <= w.th / 2;
    }
    if (hit) c = mix(c, w.color, w.alpha);
  }

  // 主体在小尺寸下整体放大一点，视觉重量才对
  const mx = (px - 512) / p.zoom + 512;
  const my = (py - 512) / p.zoom + 512;

  // 两张帆：左帆纯白，右帆稍暗，折痕不用画线也看得出来
  if (inBox(mx, my, sails.leftBB) && insideTri(mx, my, sails.left)) {
    const t = clamp((my - sails.left[0][1]) / (sails.left[1][1] - sails.left[0][1]), 0, 1);
    c = mix(hex("#FFFFFF"), hex("#F3FAF7"), t);
  } else if (inBox(mx, my, sails.rightBB) && insideTri(mx, my, sails.right)) {
    const t = clamp((my - sails.right[0][1]) / (sails.right[1][1] - sails.right[0][1]), 0, 1);
    c = mix(hex("#E6F5EE"), hex("#D3EADF"), t);
  }

  // 船身
  if (inBox(mx, my, HULL_BB) && insidePoly(mx, my, HULL)) {
    const t = clamp((my - HULL_TOP) / (736 - HULL_TOP), 0, 1);
    c = mix(hex("#FFFFFF"), hex("#E7F4ED"), t);
    // 钥匙孔是镂空的：透出底色，像船身上开的一把锁
    if (p.keyScale > 0) {
      const kx = (mx - KEY_C[0]) / p.keyScale + KEY_C[0];
      const ky = (my - KEY_C[1]) / p.keyScale + KEY_C[1];
      if (insideKeyhole(kx, ky)) c = tileColor(px, py);
    }
  }

  return [c[0], c[1], c[2], 1];
}

// ─────────────────────────── 渲染 ───────────────────────────

function render(size) {
  const p = profile(size);
  const sails = sailsFor(p);
  const ss = p.ss;
  const buf = Buffer.alloc(size * size * 4);
  const k = U / size;
  const n = ss * ss;
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      let r = 0, g = 0, b = 0, a = 0;
      for (let sy = 0; sy < ss; sy++) {
        for (let sx = 0; sx < ss; sx++) {
          const c = sample((x + (sx + 0.5) / ss) * k, (y + (sy + 0.5) / ss) * k, p, sails);
          r += c[0] * c[3];
          g += c[1] * c[3];
          b += c[2] * c[3];
          a += c[3];
        }
      }
      const i = (y * size + x) * 4;
      if (a > 0) {
        buf[i] = Math.round(r / a);
        buf[i + 1] = Math.round(g / a);
        buf[i + 2] = Math.round(b / a);
      }
      buf[i + 3] = Math.round((a / n) * 255);
    }
  }
  return buf;
}

// ─────────────────────────── PNG / ICO ───────────────────────────

let crcTable = null;
function crc32(buf) {
  if (!crcTable) {
    crcTable = new Int32Array(256);
    for (let n = 0; n < 256; n++) {
      let c = n;
      for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
      crcTable[n] = c;
    }
  }
  let c = -1;
  for (let i = 0; i < buf.length; i++) c = crcTable[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  return c ^ -1;
}
function chunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  const body = Buffer.concat([Buffer.from(type, "ascii"), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body) >>> 0);
  return Buffer.concat([len, body, crc]);
}
function pngFromRgba(rgba, w, h = w) {
  const stride = w * 4 + 1;
  const scan = Buffer.alloc(stride * h);
  for (let y = 0; y < h; y++) {
    scan[y * stride] = 0;
    rgba.copy(scan, y * stride + 1, y * w * 4, (y + 1) * w * 4);
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8;
  ihdr[9] = 6;
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", ihdr),
    chunk("IDAT", zlib.deflateSync(scan, { level: 9 })),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

// 32 位 BMP 条目（老版本 shell / 安装包最稳）
function bmpEntry(rgba, size) {
  const maskRow = Math.ceil(size / 32) * 4;
  const header = Buffer.alloc(40);
  header.writeUInt32LE(40, 0);
  header.writeInt32LE(size, 4);
  header.writeInt32LE(size * 2, 8); // XOR + AND 两段
  header.writeUInt16LE(1, 12);
  header.writeUInt16LE(32, 14);
  header.writeUInt32LE(size * size * 4 + maskRow * size, 20);
  const xor = Buffer.alloc(size * size * 4);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const src = ((size - 1 - y) * size + x) * 4;
      const dst = (y * size + x) * 4;
      xor[dst] = rgba[src + 2];
      xor[dst + 1] = rgba[src + 1];
      xor[dst + 2] = rgba[src];
      xor[dst + 3] = rgba[src + 3];
    }
  }
  return Buffer.concat([header, xor, Buffer.alloc(maskRow * size, 0)]);
}

function writeIco(file, entries) {
  const header = Buffer.alloc(6 + 16 * entries.length);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(entries.length, 4);
  let offset = 6 + 16 * entries.length;
  entries.forEach((e, i) => {
    const p = 6 + i * 16;
    header[p] = e.size >= 256 ? 0 : e.size;
    header[p + 1] = e.size >= 256 ? 0 : e.size;
    header[p + 2] = 0;
    header[p + 3] = 0;
    header.writeUInt16LE(1, p + 4);
    header.writeUInt16LE(32, p + 6);
    header.writeUInt32LE(e.data.length, p + 8);
    header.writeUInt32LE(offset, p + 12);
    offset += e.data.length;
  });
  fs.writeFileSync(file, Buffer.concat([header, ...entries.map((e) => e.data)]));
}

// ─────────────────────────── 主流程 ───────────────────────────

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const assets = path.join(root, "assets");

const t0 = Date.now();
const master = render(1024);
fs.writeFileSync(path.join(assets, "icon.png"), pngFromRgba(master, 1024));

const sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256];
const entries = sizes.map((size) => {
  const rgba = size === 1024 ? master : render(size);
  // 全部用 32 位 BMP：PNG 压缩的 256 条目虽然 Explorer 认，但 GDI+、老安装器
  // 和一部分图标工具读不了，会退回 128。多花两百来 KB 换全兼容，值。
  return { size, data: bmpEntry(rgba, size) };
});
writeIco(path.join(assets, "icon.ico"), entries);

console.log(`icon.png 1024 · icon.ico ${sizes.join("/")} · ${Date.now() - t0}ms`);

// 调试用：把所有尺寸拼一张预览条（不会被应用引用）
const sheetArg = process.argv.find((a) => a.startsWith("--sheet="));
if (sheetArg) {
  const out = sheetArg.slice("--sheet=".length);
  const pad = 10;
  const gap = 10;
  const width = pad * 2 + sizes.reduce((s, v) => s + v, 0) + gap * (sizes.length - 1);
  const height = pad * 2 + 256;
  const sheet = Buffer.alloc(width * height * 4, 0);
  // 暖白底，方便看透明边缘
  for (let i = 0; i < width * height; i++) {
    sheet[i * 4] = 0xf6;
    sheet[i * 4 + 1] = 0xf6;
    sheet[i * 4 + 2] = 0xf3;
    sheet[i * 4 + 3] = 255;
  }
  let x0 = pad;
  sizes.forEach((size) => {
    const rgba = size === 1024 ? master : render(size);
    const y0 = pad + (256 - size);
    for (let y = 0; y < size; y++) {
      for (let x = 0; x < size; x++) {
        const s = (y * size + x) * 4;
        const d = ((y0 + y) * width + (x0 + x)) * 4;
        const a = rgba[s + 3] / 255;
        sheet[d] = Math.round(rgba[s] * a + sheet[d] * (1 - a));
        sheet[d + 1] = Math.round(rgba[s + 1] * a + sheet[d + 1] * (1 - a));
        sheet[d + 2] = Math.round(rgba[s + 2] * a + sheet[d + 2] * (1 - a));
        sheet[d + 3] = 255;
      }
    }
    x0 += size + gap;
  });
  fs.writeFileSync(out, pngFromRgba(sheet, width, height));
  console.log("sheet", out);
}
