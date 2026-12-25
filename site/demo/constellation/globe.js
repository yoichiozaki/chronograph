// The globe of the Constellation demo, in WebGL 2. The GPU places every satellite from its orbital
// elements, so a frame needs only the time; route tables arrive as one small texture. The camera
// is fixed to the Earth: the view turns only when somebody turns it.
//
// SPDX-License-Identifier: MIT OR Apache-2.0

import { APPEARS, EARTH_RADIUS } from "./orbits.js";

const TAU = 2 * Math.PI;
const SPIN = 7.2921159e-5; // rad/s
const COLUMNS = 128; // nodes per row of the data textures
const FIELD_OF_VIEW = 30; // degrees, vertically
const NEAR = 0.5;
const FAR = 30;
/** How long a new or lost link lights up, in ms. */
const FLASH = 450;
const FLASHES = 1024;
/** Latency between two waves of packets, in ms, and how many times slower than light they are. */
const WAVE = 45;
const SLOWER = 50;
/** The canvas has this many pixels at most: with a graphics card, and without one. */
const PIXELS = 5_000_000;
const PIXELS_WITHOUT = 350_000;

// Shared by all programs that draw nodes: where they are, and their entry in the route table.
const NODES = `
precision highp float;
precision highp int;
uniform highp sampler2D places;   // satellite: node angle, slot angle, shell, 1; city: x, y, z, 0
uniform highp sampler2D table;    // latency in ms (-1 unreachable), next node, 1 if lost
uniform vec3 shells[8];           // radius, cosine and sine of the inclination
uniform float travelled[8];
uniform float spin;
uniform mat4 camera;
uniform vec3 above;               // direction from the Earth's center to the camera
uniform vec2 size;                // of the canvas in pixels
uniform float ratio;              // pixels per CSS pixel
uniform float phase;              // of the waves

ivec2 texel(int i) { return ivec2(i % ${COLUMNS}, i / ${COLUMNS}); }

vec3 place(int i) {
  vec4 p = texelFetch(places, texel(i), 0);
  if (p.w == 0.0) return p.xyz;
  vec3 shell = shells[int(p.z)];
  float node = p.x - spin;
  float angle = p.y + travelled[int(p.z)];
  float level = sin(angle) * shell.y;
  float along = cos(angle);
  return shell.x * vec3(cos(node) * along - sin(node) * level, sin(node) * along + cos(node) * level, sin(angle) * shell.z);
}

// From close to the source to far away from it.
vec3 ramp(float latency) {
  float t = clamp(latency / 85.0, 0.0, 1.0);
  vec3 close = vec3(0.80, 0.98, 1.00), middle = vec3(0.22, 0.62, 1.00), far = vec3(0.42, 0.28, 0.86);
  return t < 0.45 ? mix(close, middle, t / 0.45) : mix(middle, far, (t - 0.45) / 0.55);
}

// Dimmer towards the edge of the globe, where everything is drawn over everything else.
float facing(vec3 p) {
  return mix(0.12, 1.0, smoothstep(-0.15, 0.5, dot(normalize(p), above)));
}

// Packets leave the source in waves: a bright front and a tail behind it.
float wave(float latency) {
  return pow(1.0 - fract(phase - latency / ${WAVE.toFixed(1)}), 9.0);
}
`;

const SHADERS = {
  earth: [
    `#version 300 es
precision highp float;
uniform vec3 right, up, ahead;
uniform vec2 spread;
out vec3 ray;
void main() {
  vec2 corner = vec2(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0);
  ray = ahead + corner.x * spread.x * right + corner.y * spread.y * up;
  gl_Position = vec4(corner, 1.0, 1.0);
}`,
    `#version 300 es
precision highp float;
uniform vec3 eye, sun;
uniform mat4 camera;
uniform sampler2D land;
uniform float detail;
in vec3 ray;
out vec4 color;
void main() {
  vec3 d = normalize(ray);
  float b = dot(eye, d), h = b * b - dot(eye, eye) + 1.0;
  float limb = sqrt(max(0.0, dot(eye, eye) - b * b));
  vec3 air = vec3(0.16, 0.42, 0.85);
  if (h <= 0.0) {
    vec3 above = normalize(eye - b * d);
    float day = smoothstep(-0.35, 0.6, dot(above, sun));
    color = vec4(air * exp(-(limb - 1.0) * 16.0) * mix(0.18, 0.75, day), 1.0);
    gl_FragDepth = 1.0;
    return;
  }
  vec3 n = eye + (-b - sqrt(h)) * d;
  vec2 at = vec2(atan(n.y, n.x) / 6.28318531 + 0.5, asin(clamp(n.z, -1.0, 1.0)) / 3.14159265 + 0.5);
  vec3 map = textureLod(land, at, detail).rgb;
  float day = smoothstep(-0.12, 0.35, dot(n, sun));
  vec3 sea = mix(vec3(0.014, 0.024, 0.050), vec3(0.034, 0.072, 0.135), day);
  vec3 ground = mix(vec3(0.075, 0.105, 0.150), vec3(0.135, 0.205, 0.270), day);
  vec3 c = mix(sea, ground, map.r);
  c += map.g * mix(vec3(0.13, 0.19, 0.27), vec3(0.22, 0.34, 0.45), day);
  c += map.b * vec3(0.016, 0.028, 0.046);
  float rim = 1.0 + dot(n, d);
  c += air * pow(rim, 4.0) * mix(0.12, 0.55, day);
  color = vec4(c, 1.0);
  vec4 clip = camera * vec4(n, 1.0);
  gl_FragDepth = 0.5 * clip.z / clip.w + 0.5;
}`,
  ],
  // The route table as a tree: a line from every node to the next one towards the source.
  tree: [
    `#version 300 es
${NODES}
out vec4 tint;
void main() {
  int node = gl_VertexID / 2;
  vec4 entry = texelFetch(table, texel(node), 0);
  int next = int(entry.y);
  if (entry.x <= 0.0 || next < 0) { gl_Position = vec4(2.0, 2.0, 2.0, 1.0); return; }
  int end = gl_VertexID % 2 == 0 ? node : next;
  float latency = texelFetch(table, texel(end), 0).x;
  vec3 p = place(end);
  tint = vec4(ramp(latency) * (0.17 + 0.75 * wave(latency)) * facing(p), 0.0);
  gl_Position = camera * vec4(p, 1.0);
}`,
    `#version 300 es
precision mediump float;
in vec4 tint;
out vec4 color;
void main() { color = tint; }`,
  ],
  nodes: [
    `#version 300 es
${NODES}
uniform int satellites;
uniform int source;
out vec3 tint;
out float soft;
void main() {
  int node = gl_VertexID;
  vec4 entry = texelFetch(table, texel(node), 0);
  bool city = node >= satellites;
  vec3 p = place(node);
  gl_Position = camera * vec4(p, 1.0);
  float light = entry.x < 0.0 ? 0.0 : wave(entry.x);
  float dots = city ? 4.2 : 2.9 + 1.4 * light;
  tint = entry.x < 0.0 ? vec3(0.42, 0.44, 0.50) : ramp(entry.x) * (0.85 + 0.5 * light);
  tint *= mix(0.45, 1.0, facing(p));
  if (city) tint = entry.x < 0.0 ? vec3(1.0, 0.36, 0.32) : vec3(0.95, 0.97, 1.0);
  if (entry.z > 0.0) { tint = vec3(0.42, 0.10, 0.10); dots = 1.6; }
  if (node == source) { tint = vec3(1.0, 0.86, 0.45); dots = 7.0; }
  soft = 1.0 / (dots * ratio);
  gl_PointSize = dots * ratio;
}`,
    `#version 300 es
precision mediump float;
in vec3 tint;
in float soft;
out vec4 color;
void main() {
  float r = 2.0 * distance(gl_PointCoord, vec2(0.5));
  float a = 1.0 - smoothstep(1.0 - 2.0 * soft, 1.0, r);
  color = vec4(tint * a, a);
}`,
  ],
  // Wide lines between two nodes: the routes, and links that light up as they come and go.
  bands: [
    `#version 300 es
${NODES}
layout(location = 0) in ivec2 ends;
layout(location = 1) in vec2 latencies;
layout(location = 2) in vec4 look;   // red, green, blue, width in CSS pixels
layout(location = 3) in vec2 kind;   // 1: carries packets; time at which it lit up
uniform float now;
uniform float glow;
out vec4 tint;
out float side;
out float latency;
flat out float packets;
void main() {
  float age = kind.y > 0.0 ? (now - kind.y) / ${FLASH.toFixed(1)} : 0.0;
  if (age >= 1.0 || look.w == 0.0) { gl_Position = vec4(2.0, 2.0, 2.0, 1.0); return; }
  vec4 p = camera * vec4(place(ends.x), 1.0), q = camera * vec4(place(ends.y), 1.0);
  vec2 along = (q.xy / q.w - p.xy / p.w) * size;
  along = length(along) > 0.01 ? normalize(along) : vec2(1.0, 0.0);
  float end = gl_VertexID > 1 ? 1.0 : -1.0;
  side = gl_VertexID % 2 == 0 ? -1.0 : 1.0;
  float width = look.w * ratio * glow;
  vec4 at = end > 0.0 ? q : p;
  // Half a width longer at both ends, which closes the joints and makes a dot of a single node.
  at.xy += (side * vec2(-along.y, along.x) * width + 0.5 * end * along * look.w * ratio) / size * at.w;
  gl_Position = at;
  latency = end > 0.0 ? latencies.y : latencies.x;
  packets = kind.x;
  float fade = (1.0 - max(age, 0.0)) * (1.0 - max(age, 0.0));
  tint = vec4(look.rgb, 1.0) * fade;
}`,
    `#version 300 es
precision highp float;
uniform float phase;
uniform float glow;
in vec4 tint;
in float side;
in float latency;
flat in float packets;
out vec4 color;
void main() {
  float light = packets > 0.0 ? 0.62 + 1.1 * pow(1.0 - fract(phase - latency / ${WAVE.toFixed(1)}), 9.0) : 1.0;
  float edge = glow > 1.0 ? 0.20 * (1.0 - abs(side)) * (1.0 - abs(side)) : 1.0 - smoothstep(0.55, 1.0, abs(side));
  color = vec4(tint.rgb * light * edge, glow > 1.0 ? 0.0 : 0.6 * tint.a * edge);
}`,
  ],
};

function program(gl, [vertex, fragment]) {
  const out = gl.createProgram();
  for (const [type, source] of [[gl.VERTEX_SHADER, vertex], [gl.FRAGMENT_SHADER, fragment]]) {
    const shader = gl.createShader(type);
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS) && !gl.isContextLost()) throw new Error(gl.getShaderInfoLog(shader));
    gl.attachShader(out, shader);
  }
  gl.linkProgram(out);
  if (!gl.getProgramParameter(out, gl.LINK_STATUS) && !gl.isContextLost()) throw new Error(gl.getProgramInfoLog(out));
  const uniforms = {};
  const count = gl.getProgramParameter(out, gl.ACTIVE_UNIFORMS) ?? 0;
  for (let i = 0; i < count; i++) {
    const name = gl.getActiveUniform(out, i).name.replace("[0]", "");
    uniforms[name] = gl.getUniformLocation(out, name);
  }
  return { program: out, uniforms };
}

/** Land, coastlines and a grid as a picture of the Earth, 2:1. */
function picture(land, width = 2048) {
  const canvas = document.createElement("canvas");
  [canvas.width, canvas.height] = [width, width / 2];
  const draw = canvas.getContext("2d");
  const [x, y] = [(lon) => ((lon + 180) / 360) * width, (lat) => ((lat + 90) / 180) * (width / 2)];
  draw.fillStyle = "#000";
  draw.fillRect(0, 0, width, width / 2);
  draw.globalCompositeOperation = "lighter";
  draw.strokeStyle = "#00f";
  draw.lineWidth = 1;
  draw.beginPath();
  for (let lon = -180; lon < 180; lon += 30) draw.moveTo(x(lon), 0), draw.lineTo(x(lon), width / 2);
  for (let lat = -60; lat <= 60; lat += 30) draw.moveTo(0, y(lat)), draw.lineTo(width, y(lat));
  draw.stroke();
  const shapes = new Path2D();
  for (const ring of land) {
    let [lon, lat] = ring;
    shapes.moveTo(x(lon / 10), y(lat / 10));
    for (let i = 2; i < ring.length; i += 2) {
      lon += ring[i];
      lat += ring[i + 1];
      shapes.lineTo(x(lon / 10), y(lat / 10));
    }
    shapes.closePath();
  }
  draw.fillStyle = "#f00";
  draw.fill(shapes, "evenodd");
  draw.strokeStyle = "#0f0";
  draw.lineWidth = 1.6;
  draw.stroke(shapes);
  return canvas;
}

const cross = (a, b) => [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
const dot = (a, b) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
const unit = (a) => {
  const length = Math.hypot(...a);
  return a.map((x) => x / length);
};

/** Direction from the Earth's center to the sun at a point in time, good to a degree. */
export function sunAt(date) {
  const day = (date - Date.UTC(2000, 0, 1, 12)) / 86_400_000;
  const mean = ((357.529 + 0.98560028 * day) * Math.PI) / 180;
  const longitude = ((280.459 + 0.98564736 * day + 1.915 * Math.sin(mean) + 0.02 * Math.sin(2 * mean)) * Math.PI) / 180;
  const tilt = (23.439 * Math.PI) / 180;
  const declination = Math.asin(Math.sin(tilt) * Math.sin(longitude));
  const ascension = Math.atan2(Math.cos(tilt) * Math.sin(longitude), Math.cos(longitude));
  const sidereal = ((280.46061837 + 360.98564736629 * day) * Math.PI) / 180;
  const east = ascension - sidereal;
  return [Math.cos(declination) * Math.cos(east), Math.cos(declination) * Math.sin(east), Math.sin(declination)];
}

export class Globe {
  /** Throws if the browser has no WebGL 2. */
  constructor(canvas, net, land) {
    this.canvas = canvas;
    this.net = net;
    const options = { alpha: false, powerPreference: "high-performance" };
    let gl = canvas.getContext("webgl2", { ...options, antialias: true, failIfMajorPerformanceCaveat: true });
    /** Without a graphics card the processor draws, on the cores that the network needs too: then
     * the canvas gets fewer pixels, and `draw` says how long it took. */
    this.slow = gl === null;
    gl ??= canvas.getContext("webgl2", { ...options, antialias: false });
    if (gl === null) throw new Error("WebGL 2 is not available");
    this.gl = gl;
    /** Longitude and latitude in the middle of the view, and the distance of the camera in Earth
     * radii. */
    this.view = { longitude: 92, latitude: 30, distance: 5 };
    /** Where the middle of the globe is on the canvas, from -1 to 1 in each direction. */
    this.middle = [0, 0];
    this.table = new Float32Array(4 * COLUMNS * Math.ceil(net.nodes / COLUMNS)).fill(-1);
    this.lost = null;
    this.bands = { routes: null, flashes: null };
    this.routeCount = 0;
    this.flashNext = 0;
    this.flashData = new ArrayBuffer(FLASHES * 40);
    this.picture = picture(land);
    this.source = -1;
    this.setUp();
    canvas.addEventListener("webglcontextlost", (event) => event.preventDefault());
    canvas.addEventListener("webglcontextrestored", () => this.setUp());
  }

  setUp() {
    const { gl, net } = this;
    this.programs = Object.fromEntries(Object.entries(SHADERS).map(([name, source]) => [name, program(gl, source)]));
    const places = new Float32Array(this.table.length);
    for (let i = 0; i < net.satellites; i++) places.set([net.nodeAngle[net.planeOf[i]], net.slotAngle[i] % TAU, net.shellOf[i], 1], 4 * i);
    net.ground.forEach((p, i) => places.set([...p.map((x) => (x / EARTH_RADIUS) * 1.001), 0], 4 * (net.satellites + i)));
    const data = (values) => {
      const texture = gl.createTexture();
      gl.bindTexture(gl.TEXTURE_2D, texture);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA32F, COLUMNS, values.length / 4 / COLUMNS, 0, gl.RGBA, gl.FLOAT, values);
      for (const filter of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) gl.texParameteri(gl.TEXTURE_2D, filter, gl.NEAREST);
      return texture;
    };
    this.places = data(places);
    this.tableTexture = data(this.table);
    this.land = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, this.land);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGB8, gl.RGB, gl.UNSIGNED_BYTE, this.picture);
    gl.generateMipmap(gl.TEXTURE_2D);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.REPEAT);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    this.empty = gl.createVertexArray();
    // Per band: two nodes, their latencies, color and width, kind and time (40 bytes).
    const bands = (bytes) => {
      const array = gl.createVertexArray();
      const buffer = gl.createBuffer();
      gl.bindVertexArray(array);
      gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
      gl.bufferData(gl.ARRAY_BUFFER, bytes, gl.DYNAMIC_DRAW);
      gl.vertexAttribIPointer(0, 2, gl.INT, 40, 0);
      [[1, 2, 8], [2, 4, 16], [3, 2, 32]].forEach(([at, count, offset]) => gl.vertexAttribPointer(at, count, gl.FLOAT, false, 40, offset));
      for (let i = 0; i < 4; i++) gl.enableVertexAttribArray(i), gl.vertexAttribDivisor(i, 1);
      gl.bindVertexArray(null);
      return { array, buffer };
    };
    this.bands = { routes: bands(40 * 2048), flashes: bands(this.flashData) };
  }

  /** The route table on display: latency in µs and next node, by node. */
  setTable({ latency, next }, source) {
    this.source = source;
    for (let i = 0; i < latency.length; i++) {
      this.table[4 * i] = Number.isNaN(latency[i]) ? -1 : latency[i] / 1000;
      this.table[4 * i + 1] = next[i] === 0xffff ? -1 : next[i];
    }
    this.upload();
  }

  /** The satellites that are gone (1), or `null`. */
  setLost(lost) {
    for (let i = 0; i < this.net.satellites; i++) this.table[4 * i + 2] = lost?.[i] ?? 0;
    this.upload();
  }

  upload() {
    const { gl } = this;
    gl.bindTexture(gl.TEXTURE_2D, this.tableTexture);
    gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, COLUMNS, this.table.length / 4 / COLUMNS, gl.RGBA, gl.FLOAT, this.table);
  }

  /** `routes`: `{ path, color, width, packets }` with the nodes from the source on. */
  setRoutes(routes) {
    const segments = routes.flatMap((route) => route.path.slice(1).map((node, i) => [route.path[i], node, route])).slice(0, 2048);
    const bytes = new ArrayBuffer(40 * segments.length);
    const [nodes, numbers] = [new Int32Array(bytes), new Float32Array(bytes)];
    const latency = (node) => Math.max(0, this.table[4 * node]);
    segments.forEach(([a, b, { color, width, packets }], i) => {
      nodes.set([a, b], 10 * i);
      numbers.set([latency(a), latency(b), ...color, width, packets ? 1 : 0, 0], 10 * i + 2);
    });
    this.routeCount = segments.length;
    this.gl.bindBuffer(this.gl.ARRAY_BUFFER, this.bands.routes.buffer);
    this.gl.bufferSubData(this.gl.ARRAY_BUFFER, 0, bytes);
  }

  /** Lights up links that appeared or disappeared: `a, b, kind` in a row. */
  flash(links, now) {
    const [nodes, numbers] = [new Int32Array(this.flashData), new Float32Array(this.flashData)];
    for (let i = 0; i < links.length; i += 3) {
      const at = 10 * this.flashNext;
      this.flashNext = (this.flashNext + 1) % FLASHES;
      nodes.set([links[i], links[i + 1]], at);
      const satellite = links[i] === links[i + 1];
      numbers.set([0, 0, ...(links[i + 2] === APPEARS ? [0.45, 1, 0.8] : [1, 0.25, 0.2]), satellite ? 5 : 1.1, 0, now], at + 2);
    }
    this.gl.bindBuffer(this.gl.ARRAY_BUFFER, this.bands.flashes.buffer);
    this.gl.bufferSubData(this.gl.ARRAY_BUFFER, 0, this.flashData);
  }

  /** `ratio`: pixels per CSS pixel, or fewer when that would make too many. */
  resize(width, height, ratio) {
    this.ratio = Math.min(ratio, Math.sqrt((this.slow ? PIXELS_WITHOUT : PIXELS) / Math.max(1, width * height)));
    [this.canvas.width, this.canvas.height] = [width, height].map((size) => Math.max(1, Math.round(size * this.ratio)));
  }

  /** Degrees of longitude and latitude per CSS pixel in the middle of the globe. */
  get degreesPerPixel() {
    const half = Math.min(this.canvas.width, this.canvas.height) / 2 / this.ratio;
    return ((this.view.distance - 1) * Math.tan((FIELD_OF_VIEW * Math.PI) / 360) * 360) / TAU / half;
  }

  /** The latency of a node on display in µs, `null` when nothing gets there. */
  latency(node) {
    return this.table[4 * node] < 0 ? null : 1000 * this.table[4 * node];
  }

  /** The camera: its place, axes, and the matrix from Earth radii to the canvas. */
  aim() {
    const { longitude, latitude, distance } = this.view;
    const [lon, lat] = [(longitude * Math.PI) / 180, (latitude * Math.PI) / 180];
    const out = [Math.cos(lat) * Math.cos(lon), Math.cos(lat) * Math.sin(lon), Math.sin(lat)];
    const right = [-Math.sin(lon), Math.cos(lon), 0];
    const up = cross(out, right);
    const eye = out.map((x) => x * distance);
    // The globe fills the shorter side, whatever the shape of the canvas.
    const aspect = this.canvas.width / this.canvas.height;
    const tangent = Math.tan((FIELD_OF_VIEW * Math.PI) / 360) / Math.min(1, aspect);
    const [sx, sy] = [1 / (tangent * aspect), 1 / tangent];
    const [zz, zw] = [(FAR + NEAR) / (FAR - NEAR), (2 * FAR * NEAR) / (FAR - NEAR)];
    const forward = out.map((x) => -x);
    const depth = [...forward, distance];
    const row = (axis, scale, shift) => [...axis, 0].map((x, i) => x * scale + shift * depth[i]);
    const [mx, my] = this.middle;
    const rows = [row(right, sx, mx), row(up, sy, my), depth.map((x, i) => zz * x - (i === 3 ? zw : 0)), depth];
    const matrix = new Float32Array(16);
    rows.forEach((values, r) => values.forEach((x, c) => (matrix[4 * c + r] = x)));
    const spread = [tangent * aspect, tangent];
    // The direction from the camera to the middle of the canvas, which is not that of the globe.
    const ahead = forward.map((x, i) => x - mx * spread[0] * right[i] - my * spread[1] * up[i]);
    return { eye, right, up, ahead, above: out, spread, matrix };
  }

  /** Draws the network at `time` (µs of network time); `now` is the time of the page in ms.
   * Returns how long that took (ms) if it is slow, and 0 otherwise. */
  draw(time, now, { date, still = false }) {
    const { gl, net } = this;
    if (gl.isContextLost()) return 0;
    const start = performance.now();
    const seconds = time / 1e6;
    const camera = this.aim();
    this.camera = camera;
    const [width, height] = [this.canvas.width, this.canvas.height];
    gl.viewport(0, 0, width, height);
    gl.clearColor(0, 0, 0, 1);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.places);
    gl.activeTexture(gl.TEXTURE1);
    gl.bindTexture(gl.TEXTURE_2D, this.tableTexture);
    gl.activeTexture(gl.TEXTURE2);
    gl.bindTexture(gl.TEXTURE_2D, this.land);
    // The texture in use when tables are uploaded.
    gl.activeTexture(gl.TEXTURE0 + 3);

    const earth = this.programs.earth;
    gl.useProgram(earth.program);
    gl.uniform3fv(earth.uniforms.eye, camera.eye);
    gl.uniform3fv(earth.uniforms.right, camera.right);
    gl.uniform3fv(earth.uniforms.up, camera.up);
    gl.uniform3fv(earth.uniforms.ahead, camera.ahead);
    gl.uniform2fv(earth.uniforms.spread, camera.spread);
    gl.uniform3fv(earth.uniforms.sun, sunAt(date + time / 1000));
    gl.uniformMatrix4fv(earth.uniforms.camera, false, camera.matrix);
    gl.uniform1i(earth.uniforms.land, 2);
    // Texels of the picture per pixel in the middle of the globe, as a level of detail.
    const radius = (Math.min(width, height) / 2) * (1 / Math.sqrt(this.view.distance ** 2 - 1) / Math.tan((FIELD_OF_VIEW * Math.PI) / 360));
    gl.uniform1f(earth.uniforms.detail, Math.max(0, Math.log2(this.picture.width / (TAU * radius))));
    gl.enable(gl.DEPTH_TEST);
    gl.depthFunc(gl.LEQUAL);
    gl.depthMask(true);
    gl.disable(gl.BLEND);
    gl.bindVertexArray(this.empty);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    gl.depthMask(false);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
    const phase = still ? 0.12 : (now / SLOWER / WAVE) % 1000;
    const use = ({ program: name, uniforms }) => {
      gl.useProgram(name);
      gl.uniform1i(uniforms.places, 0);
      gl.uniform1i(uniforms.table, 1);
      gl.uniformMatrix4fv(uniforms.camera, false, camera.matrix);
      gl.uniform3fv(uniforms.above, camera.above);
      gl.uniform3fv(uniforms.shells, net.shells.flatMap((_, i) => [net.radius[i] / EARTH_RADIUS, ...net.tilt[i]]));
      gl.uniform1fv(uniforms.travelled, net.rate.map((rate) => (rate * seconds) % TAU));
      gl.uniform1f(uniforms.spin, (SPIN * seconds) % TAU);
      gl.uniform1f(uniforms.phase, phase);
      gl.uniform2f(uniforms.size, width, height);
      gl.uniform1f(uniforms.ratio, this.ratio);
      return uniforms;
    };
    use(this.programs.tree);
    gl.drawArrays(gl.LINES, 0, 2 * net.nodes);

    let uniforms = use(this.programs.bands);
    gl.uniform1f(uniforms.now, now);
    gl.uniform1f(uniforms.glow, 1);
    gl.bindVertexArray(this.bands.flashes.array);
    gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, FLASHES);
    gl.bindVertexArray(this.bands.routes.array);
    for (const glow of [5, 1]) {
      gl.uniform1f(uniforms.glow, glow);
      gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, this.routeCount);
    }

    uniforms = use(this.programs.nodes);
    gl.uniform1i(uniforms.satellites, net.satellites);
    gl.uniform1i(uniforms.source, this.source);
    gl.bindVertexArray(this.empty);
    gl.drawArrays(gl.POINTS, 0, net.nodes);
    gl.bindVertexArray(null);
    if (!this.slow) return 0;
    // Reading a pixel waits until the picture is done.
    gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
    return performance.now() - start;
  }

  /** Where a point (Earth radii) is on the canvas, in CSS pixels, and whether the Earth hides it. */
  project(point) {
    const { eye, matrix } = this.camera ?? this.aim();
    const at = (r) => matrix[r] * point[0] + matrix[4 + r] * point[1] + matrix[8 + r] * point[2] + matrix[12 + r];
    const w = at(3);
    const ray = unit(point.map((x, i) => x - eye[i]));
    const b = dot(eye, ray);
    const h = b * b - dot(eye, eye) + 0.998;
    const hidden = h > 0 && -b - Math.sqrt(h) < Math.hypot(...point.map((x, i) => x - eye[i])) - 1e-3;
    return {
      x: ((at(0) / w + 1) / 2) * (this.canvas.width / this.ratio),
      y: ((1 - at(1) / w) / 2) * (this.canvas.height / this.ratio),
      hidden,
    };
  }

  /** A node's place in Earth radii at `time`. */
  locate(node, positions) {
    const { net } = this;
    const p = node < net.satellites ? positions.subarray(3 * node, 3 * node + 3) : net.ground[node - net.satellites];
    return [p[0] / EARTH_RADIUS, p[1] / EARTH_RADIUS, p[2] / EARTH_RADIUS];
  }

  /** The visible node closest to a point of the canvas (CSS pixels), within `reach` pixels; cities
   * win over satellites. */
  pick(x, y, time, reach = 12) {
    const positions = this.net.positions(time / 1e6);
    let best = null;
    let nearest = reach;
    for (let node = 0; node < this.net.nodes; node++) {
      if (this.table[4 * node + 2] > 0) continue;
      const at = this.project(this.locate(node, positions));
      const away = Math.hypot(at.x - x, at.y - y) - (node >= this.net.satellites ? 5 : 0);
      if (!at.hidden && away < nearest) [best, nearest] = [node, away];
    }
    return best;
  }
}
