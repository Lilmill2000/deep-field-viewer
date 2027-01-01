//! Drawings for the SVG tests (P6-F7), made here so that no test needs a file:
//! `all` has one for every part of SVG the item names, `icon`, `chart`, `map`
//! and `filters` are what the times are taken with.
//!
//! The pictures inside (`data:` URLs) are made by the caller's own encoders:
//! `pictures`.

#![allow(dead_code)]

use std::fmt::Write;

/// A drawing: its name (also the file's, with `.svg` or `.svgz`) and its bytes.
pub type Drawing = (&'static str, Vec<u8>);

/// Files to put inside a drawing.
pub struct Pictures {
    pub png: Vec<u8>,
    pub jpeg: Vec<u8>,
}

/// Numbers that look like chance and are the same every time.
pub struct Chance(pub u64);

impl Chance {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    /// From `a` to `b`.
    pub fn at(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * (self.next() % 100_000) as f64 / 100_000.0
    }
}

pub fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len() * 4 / 3 + 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { A[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

/// A gzip file with `data` in it as it is ("stored" blocks: no packer needed).
pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\xff".to_vec();
    let mut blocks = data.chunks(65535).peekable();
    while let Some(b) = blocks.next() {
        out.push(blocks.peek().is_none() as u8);
        out.extend_from_slice(&(b.len() as u16).to_le_bytes());
        out.extend_from_slice(&(!(b.len() as u16)).to_le_bytes());
        out.extend_from_slice(b);
    }
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { crc >> 1 ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    out.extend_from_slice(&(!crc).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

fn utf16(text: &str, big: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for u in std::iter::once(0xFEFF).chain(text.encode_utf16()) {
        out.extend_from_slice(&if big { u.to_be_bytes() } else { u.to_le_bytes() });
    }
    out
}

/// `body` in an <svg> of `w` x `h`.
pub fn svg(w: u32, h: u32, body: &str) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" \
         width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\n{body}\n</svg>\n"
    )
}

/// The drawings that need no font.
pub fn without_text(p: &Pictures) -> Vec<Drawing> {
    let mut out: Vec<Drawing> = Vec::new();
    let mut put = |name: &'static str, w: u32, h: u32, body: &str| out.push((name, svg(w, h, body).into_bytes()));

    put("shapes", 320, 240, r##"
        <rect x="10.5" y="10" width="80" height="60" fill="#3a6"/>
        <rect x="100" y="10.3" width="80.7" height="60" rx="14" ry="9" fill="tomato" stroke="#222" stroke-width="3"/>
        <circle cx="230" cy="45" r="34.4" fill="steelblue" fill-opacity=".6"/>
        <ellipse cx="60" cy="130" rx="50" ry="27" fill="none" stroke="purple" stroke-width="5.5"/>
        <line x1="130" y1="95" x2="300" y2="160" stroke="orange" stroke-width="7"/>
        <polyline points="20,180 60,220 90,175 130,230 160,190" fill="none" stroke="navy" stroke-width="2.3"/>
        <polygon points="200,170 310,190 280,235 215,228" fill="rgb(20%,70%,40%)" stroke="black"/>"##);

    put("path_commands", 300, 300, r##"
        <path d="M10 80 C 40 10, 65 10, 95 80 S 150 150, 180 80 l20 0 h30 v-40 H250 V90 z" fill="#8ac" stroke="#124" stroke-width="2"/>
        <path d="M10 180 Q 52.5 110, 95 180 T 180 180 t60 0" fill="none" stroke="crimson" stroke-width="4"/>
        <path d="M20 280a45 25 -30 0 1 50-25l20-10a25 60 30 1 1 50 25a20 20 0 0 0 40 0L280 280Z" fill="gold" stroke="#333"/>
        <path d="m200 200 40 5-10 30q-20 30-50-10z m50 0 30 0 0 30 -30 0z" fill="teal" fill-rule="evenodd"/>"##);

    put("stroke_joins", 360, 200, r##"
        <g fill="none" stroke="#345" stroke-width="16">
        <path d="M20 80L50 20L80 80" stroke-linejoin="miter"/><path d="M110 80L140 20L170 80" stroke-linejoin="round"/>
        <path d="M200 80L230 20L260 80" stroke-linejoin="bevel"/><path d="M290 80L305 20L320 80" stroke-linejoin="miter" stroke-miterlimit="2"/>
        <path d="M20 170L50 110L80 170Z" stroke-linejoin="miter-clip"/><path d="M110 170c10-60 60-60 40-10z" stroke-linejoin="arcs"/>
        <path d="M200 120h60v50h-60z" stroke-linejoin="round" stroke-width="9.5"/><path d="M290 120l60 45m-60 0l60-45" stroke-width="5"/></g>"##);

    put("stroke_caps_and_dashes", 340, 260, r##"
        <g fill="none" stroke="#222" stroke-width="12"><path d="M30 25H310" stroke-linecap="butt"/>
        <path d="M30 50H310" stroke-linecap="round"/><path d="M30 75H310" stroke-linecap="square"/>
        <path d="M30 100H310" stroke-dasharray="20 9"/><path d="M30 125H310" stroke-dasharray="20 9 4" stroke-dashoffset="13"/>
        <path d="M30 150H310" stroke-dasharray="0 18" stroke-linecap="round"/>
        <circle cx="80" cy="210" r="35" stroke-width="6" stroke-dasharray="5% 3%"/>
        <path d="M150 240c40-90 80 30 150-60" stroke-width="4" stroke-dasharray="14 5 2 5" stroke-linecap="round"/></g>"##);

    let mut thin = String::from("<g fill=\"none\" stroke=\"#000\">");
    for i in 0..18 {
        let _ = write!(thin, "<path d=\"M{} 5L{} 150C{} 180 {} 190 290 {}\" stroke-width=\"{}\"/>", 8 + i * 9, 40 + i * 13, 60 + i * 5, 200 - i * 3, 160 + i * 7, 0.1 + i as f64 * 0.11);
    }
    put("thin_lines", 300, 300, &(thin + "</g><path d=\"M5 295.5H295M150.5 200V290\" stroke=\"red\"/>"));

    put("linear_gradients", 320, 240, r##"<defs>
        <linearGradient id="a"><stop offset="0" stop-color="#f60"/><stop offset=".5" stop-color="#fff" stop-opacity=".4"/><stop offset="1" stop-color="#06f"/></linearGradient>
        <linearGradient id="b" xlink:href="#a" x1="0" y1="0" x2="0" y2="1"/>
        <linearGradient id="c" xlink:href="#a" gradientUnits="userSpaceOnUse" x1="180" y1="20" x2="215" y2="55" spreadMethod="reflect"/>
        <linearGradient id="d" href="#a" x2=".3" spreadMethod="repeat" gradientTransform="rotate(25) scale(.7)"/>
        <linearGradient id="e"><stop offset="0" stop-color="red"/><stop offset=".3" stop-color="red"/><stop offset=".3" stop-color="blue"/><stop offset="1" stop-color="lime"/></linearGradient></defs>
        <rect x="10" y="10" width="140" height="60" fill="url(#a)"/><rect x="10" y="85" width="140" height="60" fill="url(#b)"/>
        <rect x="170" y="10" width="140" height="60" fill="url(#c)"/><rect x="170" y="85" width="140" height="60" fill="url(#d)" opacity=".8"/>
        <path d="M20 200C80 120 200 280 300 180" fill="none" stroke="url(#e)" stroke-width="22"/>"##);

    put("radial_gradients", 320, 220, r##"<defs>
        <radialGradient id="a"><stop offset=".05" stop-color="white"/><stop offset=".6" stop-color="#c33"/><stop offset="1" stop-color="#300"/></radialGradient>
        <radialGradient id="b" xlink:href="#a" fx=".25" fy=".3"/>
        <radialGradient id="c" xlink:href="#a" gradientUnits="userSpaceOnUse" cx="250" cy="60" r="22" spreadMethod="reflect"/>
        <radialGradient id="d" xlink:href="#a" r=".25" fr=".05" spreadMethod="repeat" gradientTransform="skewX(20)"/></defs>
        <circle cx="60" cy="60" r="50" fill="url(#a)"/><ellipse cx="160" cy="60" rx="40" ry="55" fill="url(#b)"/>
        <rect x="205" y="10" width="100" height="100" fill="url(#c)"/><rect x="10" y="125" width="290" height="85" fill="url(#d)"/>"##);

    put("patterns", 320, 240, r##"<defs>
        <pattern id="a" width="20" height="20" patternUnits="userSpaceOnUse"><rect width="10" height="10" fill="#e63"/><rect x="10" y="10" width="10" height="10" fill="#36e"/></pattern>
        <pattern id="b" width=".2" height=".25" viewBox="0 0 10 10"><circle cx="5" cy="5" r="4" fill="green"/></pattern>
        <pattern id="c" width="17.3" height="13.7" patternUnits="userSpaceOnUse" patternTransform="rotate(30) scale(1.4)"><path d="M0 0L17.3 13.7M17.3 0L0 13.7" stroke="#222"/></pattern>
        <pattern id="d" width="40" height="40" patternUnits="userSpaceOnUse"><rect width="38" height="38" fill="url(#a)" opacity=".5"/></pattern></defs>
        <rect x="10" y="10" width="140" height="100" fill="url(#a)"/><ellipse cx="240" cy="60" rx="70" ry="50" fill="url(#b)" stroke="black"/>
        <rect x="10" y="125" width="140" height="100" fill="url(#c)"/><path d="M180 130h120v90h-120z" fill="url(#d)" stroke="url(#a)" stroke-width="12"/>"##);

    put("clip_paths", 320, 240, r##"<defs>
        <clipPath id="a"><circle cx="75" cy="60" r="45"/></clipPath>
        <clipPath id="b" clip-path="url(#a)"><rect x="60" y="30" width="80" height="80"/></clipPath>
        <clipPath id="c" clipPathUnits="objectBoundingBox"><path d="M.5 0L1 1H0z"/><rect x="0" y="0" width=".3" height=".4"/></clipPath>
        <clipPath id="d"><path clip-rule="evenodd" d="M180 130h120v100h-120z M200 150h80v60h-80z"/></clipPath>
        <clipPath id="e"><g clip-path="url(#d)"><circle cx="240" cy="180" r="55"/></g></clipPath></defs>
        <rect x="10" y="10" width="140" height="100" fill="#69c" clip-path="url(#a)"/><rect x="10" y="10" width="140" height="100" fill="#c33" clip-path="url(#b)"/>
        <rect x="170" y="10" width="130" height="100" fill="#393" clip-path="url(#c)"/>
        <g clip-path="url(#d)"><rect x="170" y="120" width="140" height="115" fill="#e90"/><circle cx="240" cy="180" r="50" fill="#408"/></g>
        <rect x="170" y="120" width="140" height="115" fill="#08f8" clip-path="url(#e)"/>
        <g clip-path="url(#nothing)"><rect x="20" y="150" width="60" height="60" fill="#777"/></g>"##);

    put("clip_rectangles", 320, 240, r##"<defs>
        <clipPath id="a"><rect x="20.3" y="10.7" width="120.45" height="150.2"/></clipPath>
        <clipPath id="b" clip-path="url(#a)"><path d="M40 30H130.6V100.4H40z"/></clipPath>
        <clipPath id="c"><rect x="0" y="0" width=".9" height="190"/></clipPath>
        <clipPath id="d"><rect x="170" y="120.2" width="100" height=".7"/></clipPath>
        <clipPath id="e"><path d="M200 140Q300 140 300 220L200 220z"/></clipPath>
        <clipPath id="f"><rect x="10" y="180" width="100" height="30" rx="9"/></clipPath></defs>
        <g clip-path="url(#a)"><path d="M0 0L200 200M0 90C90 20 120 180 200 60" stroke="#c20" stroke-width="9" fill="#08f3"/></g>
        <circle cx="80" cy="70" r="50" fill="#2a4" fill-opacity=".6" clip-path="url(#b)"/>
        <g transform="translate(300 20) scale(-1 1.13)" clip-path="url(#a)"><path d="M0 0L200 200M0 90C90 20 120 180 200 60" stroke="#24c" stroke-width="7" fill="#fa05"/></g>
        <g transform="rotate(20 160 120)" clip-path="url(#a)" opacity=".7"><circle cx="100" cy="100" r="60" fill="#808"/></g>
        <g transform="translate(150 20)" clip-path="url(#c)"><rect width="20" height="200" fill="#000"/></g>
        <rect x="160" y="100" width="120" height="50" fill="#000" clip-path="url(#d)"/>
        <rect x="190" y="130" width="120" height="100" fill="#990" clip-path="url(#e)"/><rect y="170" width="120" height="50" fill="#099" clip-path="url(#f)"/>"##);

    put("masks", 320, 240, r##"<defs>
        <linearGradient id="g"><stop offset="0" stop-color="white"/><stop offset="1" stop-color="black"/></linearGradient>
        <mask id="a"><rect x="0" y="0" width="160" height="120" fill="url(#g)"/></mask>
        <mask id="b" style="mask-type:alpha"><circle cx="240" cy="60" r="45" fill="#000" fill-opacity=".7"/></mask>
        <mask id="c" maskContentUnits="objectBoundingBox" x="0" y="0" width="1" height="1"><rect width=".5" height="1" fill="#fff"/><circle cx=".75" cy=".5" r=".2" fill="#999"/></mask>
        <mask id="d" mask="url(#e)"><rect x="170" y="130" width="140" height="100" fill="#fff"/></mask>
        <mask id="e" color-interpolation="linearRGB"><circle cx="240" cy="180" r="45" fill="#aaa"/></mask></defs>
        <rect x="10" y="10" width="140" height="100" fill="crimson" mask="url(#a)"/><rect x="170" y="10" width="140" height="100" fill="navy" mask="url(#b)"/>
        <rect x="10" y="130" width="140" height="100" fill="green" mask="url(#c)"/><rect x="170" y="130" width="140" height="100" fill="purple" mask="url(#d)"/>"##);

    put("opacity_groups", 300, 200, r##"
        <g opacity=".6"><rect x="10" y="10" width="120" height="120" fill="red"/><rect x="60" y="60" width="120" height="120" fill="blue"/>
        <g opacity=".5"><circle cx="150" cy="70" r="50" fill="lime"/><circle cx="190" cy="100" r="50.5" fill="yellow"/></g></g>
        <g opacity="0"><rect width="300" height="200"/></g><g opacity=".3" transform="rotate(20 200 150)"><path d="M150 120h100v60h-100z" fill="#0ff" stroke="#000" stroke-width="6"/></g>"##);

    let mut blends = String::from("<rect width=\"400\" height=\"250\" fill=\"#dda\"/><rect y=\"60\" width=\"400\" height=\"70\" fill=\"#48c\"/>");
    let modes = ["normal", "multiply", "screen", "overlay", "darken", "lighten", "color-dodge", "color-burn", "hard-light", "soft-light", "difference", "exclusion", "hue", "saturation", "color", "luminosity"];
    for (i, m) in modes.iter().enumerate() {
        let (x, y) = (10 + (i % 8) * 48, 20 + (i / 8) * 120);
        let _ = write!(blends, "<circle cx=\"{}\" cy=\"{}\" r=\"28.5\" fill=\"#c64\" fill-opacity=\".85\" style=\"mix-blend-mode:{m}\"/>", x + 22, y + 40);
    }
    put("blend_modes", 400, 250, &(blends + "<g style=\"isolation:isolate\"><rect x=\"5\" y=\"5\" width=\"60\" height=\"12\" fill=\"red\" style=\"mix-blend-mode:multiply\"/></g>"));

    put("css", 300, 200, r##"<style type="text/css"><![CDATA[
        .a { fill: #b22; stroke: #000; stroke-width: 2px } #b { fill: green } g > rect { fill: orange }
        g rect.c { fill: #06c !important } .a.big { stroke-width: 6 } rect:first-child { opacity: .5 } * { stroke-linejoin: round }
        circle[r="20"] { fill: black } /* a note */ @media print { .a { fill: white } }
        ]]></style>
        <rect class="a" x="10" y="10" width="60" height="60"/><rect class="a big" x="90" y="10" width="60" height="60"/>
        <circle id="b" cx="200" cy="40" r="30"/><circle cx="260" cy="40" r="20" fill="red"/>
        <g><rect x="10" y="100" width="60" height="60"/><rect class="c" x="90" y="100" width="60" height="60" style="fill:red"/><rect x="170" y="100" width="60" height="60" style="fill:#808;stroke:#ff0;stroke-width:4"/></g>"##);

    put("use_and_symbol", 320, 240, r##"<defs><g id="tree"><path d="M0 40L20 0L40 40z" fill="green"/><rect x="16" y="40" width="8" height="14" fill="#752"/></g>
        <symbol id="s" viewBox="0 0 50 50"><circle cx="25" cy="25" r="24" fill="currentColor"/><path d="M5 25h40" stroke="white" stroke-width="6"/></symbol></defs>
        <use xlink:href="#tree" x="10" y="10"/><use href="#tree" x="70" y="10" transform="scale(1.3)"/><use xlink:href="#tree" transform="translate(200 20) rotate(15)" opacity=".5"/>
        <use xlink:href="#s" x="10" y="110" width="100" height="100" color="crimson"/><use xlink:href="#s" x="130" y="130" width="60" height="100" style="color:navy"/>
        <use xlink:href="#s" x="220" y="120" width="80" height="50" color="#080"/><use href="#me" id="me"/>"##);

    put("nested_svg", 300, 200, r##"<rect width="300" height="200" fill="#eee"/>
        <svg x="20" y="20" width="100" height="100" viewBox="0 0 10 10"><rect width="10" height="10" fill="#9cf"/><circle cx="9" cy="9" r="4" fill="red"/></svg>
        <svg x="140" y="20" width="50%" height="80" viewBox="0 0 40 10" preserveAspectRatio="xMinYMax meet"><rect width="40" height="10" fill="gold"/>
        <svg x="50%" y="2" width="10" height="6" overflow="visible"><circle cx="5" cy="3" r="6" fill="#0808"/></svg></svg>
        <svg x="140" y="120" width="90" height="60" viewBox="0 0 10 10" preserveAspectRatio="none"><circle cx="5" cy="5" r="5" fill="#363"/></svg>"##);

    put("current_colour", 200, 120, r##"<g color="#c50"><rect x="10" y="10" width="50" height="50" fill="currentColor"/>
        <g color="teal" fill="currentColor" stroke="inherit"><rect x="70" y="10" width="50" height="50"/><g fill="inherit" stroke="currentColor" stroke-width="5"><circle cx="160" cy="35" r="24" color="black"/></g></g>
        <path d="M10 80h180" stroke="currentColor" stroke-width="8"/></g><rect x="10" y="95" width="30" height="15" fill="hsl(200,80%,40%)"/><rect x="50" y="95" width="30" height="15" fill="rgba(200,0,0,.4)"/><rect x="90" y="95" width="30" height="15" fill="#12f8"/>"##);

    put("transforms", 300, 300, r##"<rect x="-20" y="-20" width="40" height="40" fill="#36c" transform="translate(60 60) rotate(30)"/>
        <rect width="50" height="40" fill="#c63" transform="matrix(1 .3 -.4 1.2 150 30)"/><rect width="50" height="40" fill="#3c6" transform="translate(220,40)skewX(-25) skewY(10)"/>
        <g transform="translate(80 200) scale(1.5 .8)"><g transform="rotate(-20)"><circle r="40" fill="none" stroke="#000" stroke-width="9"/><path d="M-30 0H30" stroke="red" stroke-width="5" vector-effect="non-scaling-stroke"/></g></g>
        <rect x="190" y="170" width="80" height="80" fill="#909" fill-opacity=".5" transform="rotate(45)" style="transform-origin:230px 210px"/><rect x="190" y="170" width="80" height="80" fill="none" stroke="#909" transform="rotate(10 230 210) scale(-1 1) translate(-460 0)"/>"##);

    put("markers", 320, 200, r##"<defs><marker id="arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M0 0L10 5L0 10z" fill="#a00"/></marker>
        <marker id="dot" refX="4" refY="4" markerWidth="8" markerHeight="8" markerUnits="userSpaceOnUse"><circle cx="4" cy="4" r="3.5" fill="blue" stroke="white"/></marker></defs>
        <path d="M30 40L150 30L280 90" fill="none" stroke="#333" stroke-width="3" marker-start="url(#arrow)" marker-end="url(#arrow)" marker-mid="url(#dot)"/>
        <polyline points="20,150 60,110 100,170 150,120 200,180 290,130" fill="none" stroke="#080" stroke-width="2" style="marker:url(#dot)"/>"##);

    put("switch_and_hidden", 240, 120, r##"<switch><rect requiredFeatures="none" width="50" height="50" fill="red"/><rect systemLanguage="xx" width="50" height="50" fill="blue"/><rect x="10" y="10" width="50" height="50" fill="green"/><rect width="99" height="99" fill="red"/></switch>
        <g display="none"><rect width="240" height="120"/></g><g visibility="hidden"><rect width="240" height="120" fill="red"/><circle visibility="visible" cx="110" cy="40" r="28" fill="#06a"/></g><a xlink:href="http://example.com/"><rect x="160" y="10" width="60" height="60" fill="#a60"/></a>
        <script>alert(1)</script><foreignObject width="50" height="50"><p xmlns="http://www.w3.org/1999/xhtml">x</p></foreignObject><rect x="10" y="80" width="0" height="20" fill="red"/><circle cx="50" cy="90" r="-4" fill="red"/>"##);

    put("paint_order_and_rules", 320, 180, r##"<path d="M80 10L120 150L10 60H150L40 150z" fill="#e80" stroke="#024" stroke-width="10" paint-order="stroke"/>
        <path d="M80 10L120 150L10 60H150L40 150z" transform="translate(160 0)" fill="#08e" fill-rule="evenodd" stroke="#420" stroke-width="3"/>"##);

    put("crisp_edges", 200, 200, r##"<g shape-rendering="crispEdges"><rect x="10.4" y="10.6" width="60.5" height="60.2" fill="#333"/><circle cx="140" cy="50" r="35.5" fill="#a33"/><path d="M10 120L190 180" stroke="#06c" stroke-width="4"/><path d="M10 150L190 190" stroke="#000" stroke-width=".4"/></g>"##);

    // Edges that lie on each other: their order when a row begins is history.
    let mut tiles = String::from("<path fill=\"#247\" d=\"");
    for y in 0..24 {
        for x in 0..24 {
            if (x * 7 + y * 5 + x * y) % 3 != 0 {
                let _ = write!(tiles, "M{} {}h12.5v12.5h-12.5z", x as f64 * 12.5, y as f64 * 12.5);
            }
        }
    }
    put("edges_that_meet", 300, 300, &(tiles + "\"/><path d=\"M0 0L300 300L300 0L0 300ZM150 0V300H150ZM0 150H300L150 300L150 0Z\" fill=\"#c408\"/>"));

    let mut heap = String::new();
    let mut c = Chance(7);
    for _ in 0..220 {
        let _ = write!(heap, "<path d=\"M{:.2} {:.2}C{:.2} {:.2} {:.2} {:.2} {:.2} {:.2}Q{:.2} {:.2} {:.2} {:.2}z\" fill=\"#{:06x}\" fill-opacity=\"{:.2}\" stroke=\"#{:06x}\" stroke-width=\"{:.2}\"/>",
            c.at(-50.0, 550.0), c.at(-50.0, 550.0), c.at(-50.0, 550.0), c.at(-50.0, 550.0), c.at(-50.0, 550.0), c.at(-50.0, 550.0), c.at(-50.0, 550.0), c.at(-50.0, 550.0),
            c.at(-50.0, 550.0), c.at(-50.0, 550.0), c.at(-50.0, 550.0), c.at(-50.0, 550.0), c.next() & 0xffffff, c.at(0.1, 1.0), c.next() & 0xffffff, c.at(0.0, 4.0));
    }
    put("many_curves", 500, 500, &heap);

    // -- filters ------------------------------------------------------------------
    put("filter_blur", 300, 200, r##"<defs><filter id="a"><feGaussianBlur stdDeviation="5"/></filter><filter id="b" x="-50%" y="-50%" width="200%" height="200%"><feGaussianBlur stdDeviation="12 0"/></filter>
        <filter id="c" color-interpolation-filters="sRGB"><feGaussianBlur stdDeviation=".7"/></filter></defs>
        <rect x="20" y="20" width="80" height="60" fill="#c33" filter="url(#a)"/><circle cx="200" cy="60" r="35" fill="#36c" filter="url(#b)"/><path d="M20 120H280V180H20z" fill="#3a3" filter="url(#c)"/>
        <rect x="120" y="100" width="60" height="60" fill="#000" style="filter:blur(3px)"/>"##);

    put("filter_shadow", 300, 200, r##"<defs><filter id="a" x="-20%" y="-20%" width="150%" height="150%"><feOffset in="SourceAlpha" dx="6" dy="8" result="o"/><feGaussianBlur in="o" stdDeviation="4" result="b"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter></defs>
        <rect x="20" y="20" width="110" height="70" rx="10" fill="#fc3" filter="url(#a)"/><circle cx="210" cy="60" r="40" fill="#39c" style="filter:drop-shadow(5px 6px 3px rgba(0,0,0,.5))"/>
        <g filter="url(#a)" transform="translate(150 110) rotate(12)"><path d="M0 0h120v50h-120z" fill="#fff" stroke="#333"/><circle cx="30" cy="25" r="15" fill="red"/></g>"##);

    put("filter_colours", 320, 220, r##"<defs><linearGradient id="g"><stop offset="0" stop-color="#e22"/><stop offset=".5" stop-color="#2c4"/><stop offset="1" stop-color="#24e"/></linearGradient>
        <filter id="a"><feColorMatrix type="saturate" values=".2"/></filter><filter id="b"><feColorMatrix type="hueRotate" values="90"/></filter>
        <filter id="c"><feColorMatrix values="0 1 0 0 0 0 0 1 0 0 1 0 0 0 0 0 0 0 .7 0"/></filter><filter id="d"><feColorMatrix type="luminanceToAlpha"/></filter>
        <filter id="e"><feComponentTransfer><feFuncR type="gamma" exponent="2.2"/><feFuncG type="discrete" tableValues="0 .5 1"/><feFuncB type="linear" slope=".5" intercept=".3"/></feComponentTransfer></filter></defs>
        <g fill="url(#g)"><rect x="10" y="10" width="140" height="55" filter="url(#a)"/><rect x="165" y="10" width="140" height="55" filter="url(#b)"/><rect x="10" y="80" width="140" height="55" filter="url(#c)"/>
        <rect x="165" y="80" width="140" height="55" filter="url(#d)"/><rect x="10" y="150" width="140" height="55" filter="url(#e)"/><rect x="165" y="150" width="140" height="55" filter="sepia(.8) contrast(120%)"/></g>"##);

    put("filter_light_and_noise", 320, 220, r##"<defs>
        <filter id="a"><feTurbulence type="fractalNoise" baseFrequency=".05" numOctaves="3" seed="4"/><feComposite in2="SourceGraphic" operator="in"/></filter>
        <filter id="b"><feTurbulence baseFrequency=".03" result="n"/><feDisplacementMap in="SourceGraphic" in2="n" scale="18" xChannelSelector="R" yChannelSelector="G"/></filter>
        <filter id="c"><feGaussianBlur in="SourceAlpha" stdDeviation="3"/><feSpecularLighting surfaceScale="5" specularExponent="20" lighting-color="#fff" result="s"><fePointLight x="60" y="120" z="60"/></feSpecularLighting><feComposite in="SourceGraphic" in2="s" operator="arithmetic" k2="1" k3="1"/></filter>
        <filter id="d"><feDiffuseLighting lighting-color="#fc8" surfaceScale="3"><feDistantLight azimuth="45" elevation="40"/></feDiffuseLighting></filter></defs>
        <rect x="10" y="10" width="140" height="90" filter="url(#a)"/><rect x="170" y="20" width="120" height="70" fill="#36a" stroke="#000" stroke-width="4" filter="url(#b)"/>
        <circle cx="80" cy="160" r="45" fill="#a33" filter="url(#c)"/><circle cx="230" cy="160" r="45" fill="#a33" filter="url(#d)"/>"##);

    put("filter_the_rest", 320, 220, r##"<defs>
        <filter id="a"><feMorphology operator="dilate" radius="3"/></filter><filter id="b"><feMorphology radius="2 1"/></filter>
        <filter id="c"><feConvolveMatrix kernelMatrix="1 0 0 0 1 0 0 0 1"/></filter><filter id="d" x="0" y="0" width="1" height="1"><feFlood x="10" y="150" width="12" height="12" flood-color="#08c" flood-opacity=".6"/><feOffset x="10" y="150" width="20" height="20"/><feTile/></filter>
        <filter id="e"><feBlend in2="SourceAlpha" mode="multiply"/><feFlood flood-color="red" result="f"/><feComposite in="SourceGraphic" in2="f" operator="xor"/></filter></defs>
        <path d="M20 20L70 90M70 20L20 90" stroke="#000" stroke-width="6" filter="url(#a)"/><path d="M110 20L160 90M160 20L110 90" stroke="#000" stroke-width="12" filter="url(#b)"/>
        <rect x="200" y="20" width="70" height="60" fill="none" stroke="#080" stroke-width="5" filter="url(#c)"/><rect x="10" y="150" width="130" height="60" filter="url(#d)"/><circle cx="230" cy="160" r="40" fill="#c0c8" filter="url(#e)"/>"##);

    put("filter_in_groups", 300, 220, r##"<defs><filter id="a"><feGaussianBlur stdDeviation="3"/></filter><clipPath id="c"><circle cx="100" cy="100" r="80"/></clipPath><mask id="m"><rect width="300" height="220" fill="#ccc"/></mask></defs>
        <g clip-path="url(#c)" opacity=".8"><rect width="200" height="200" fill="#ddf"/><g filter="url(#a)" mask="url(#m)"><path d="M20 20h160l-80 150z" fill="#b40"/><rect x="60" y="60" width="50" height="50" fill="#04b" filter="url(#a)" opacity=".7"/></g></g>
        <g transform="rotate(30 230 110)"><rect x="190" y="70" width="80" height="80" fill="#275" filter="url(#a)"/></g>"##);

    // -- pictures inside --------------------------------------------------------------
    let (png, jpeg) = (base64(&p.png), base64(&p.jpeg));
    put("embedded_png", 320, 200, &format!(r##"<rect width="320" height="200" fill="#ffd"/><image x="10" y="10" width="140" height="120" xlink:href="data:image/png;base64,{png}"/>
        <image x="170" y="10" width="140" height="60" preserveAspectRatio="xMidYMid slice" href="data:image/png;base64,{png}"/>
        <image x="170" y="90" width="90" height="90" image-rendering="optimizeSpeed" transform="rotate(10 200 130)" opacity=".7" xlink:href="data:;base64,{png}"/>
        <image x="10" y="140" xlink:href="secret.png" width="50" height="50"/><image x="70" y="140" href="http://127.0.0.1:9/x.png" width="50" height="50"/><image href="file:///C:/Windows/Web/Screen/img100.jpg" width="99" height="99"/>"##));
    put("embedded_jpeg", 320, 200, &format!(r##"<image x="10" y="10" width="300" height="180" preserveAspectRatio="none" xlink:href="data:image/jpeg;base64,{jpeg}"/><circle cx="160" cy="100" r="40" fill="none" stroke="#fff" stroke-width="5"/>"##));
    let inner = svg(40, 30, "<rect width=\"40\" height=\"30\" fill=\"#fc0\"/><circle cx=\"20\" cy=\"15\" r=\"12\" fill=\"#05a\" fill-opacity=\".8\"/>");
    put("svg_in_svg", 300, 200, &format!(r##"<image x="10" y="10" width="200" height="150" href="data:image/svg+xml;base64,{}"/><image x="200" y="100" width="80" height="80" xlink:href="data:image/svg+xml;utf8,{}"/>"##,
        base64(inner.as_bytes()), inner.replace('%', "%25").replace('#', "%23").replace('"', "'").replace('\n', " ").replace('<', "%3C").replace('>', "%3E")));

    // -- how the file is written -----------------------------------------------------
    let plain = "<rect x=\"8\" y=\"8\" width=\"84\" height=\"64\" fill=\"#a3c\"/><path d=\"M10 90C40 60 70 110 95 85\" stroke=\"#063\" stroke-width=\"5\" fill=\"none\"/>";
    let head = |attrs: &str| format!("<svg xmlns=\"http://www.w3.org/2000/svg\" {attrs}>{plain}</svg>");
    out.push(("packed.svgz", gzip(head("width=\"100\" height=\"100\"").as_bytes())));
    out.push(("utf16_little", utf16(&format!("<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n{}", head("width=\"100\" height=\"100\"")), false)));
    out.push(("utf16_big", utf16(&format!("<?xml version=\"1.0\" encoding=\"utf-16\"?>\n{}", head("width=\"100\" height=\"100\"")), true)));
    out.push(("utf8_with_a_mark", format!("\u{FEFF}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<!-- é漢 -->{}", head("width=\"100\" height=\"100\"")).into_bytes()));
    let mut latin = b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><!-- caf\xe9 -->".to_vec();
    latin.extend_from_slice(head("width=\"100\" height=\"100\"").as_bytes());
    out.push(("latin1", latin));
    out.push(("illustrator", format!(r##"<?xml version="1.0" encoding="utf-8"?>
<!-- Generator: Adobe Illustrator 16.0.0, SVG Export Plug-In . SVG Version: 6.00 Build 0)  -->
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd" [
	<!ENTITY ns_extend "http://ns.adobe.com/Extensibility/1.0/">
	<!ENTITY ns_ai "http://ns.adobe.com/AdobeIllustrator/10.0/">
	<!ENTITY ns_svg "http://www.w3.org/2000/svg">
	<!ENTITY ns_xlink "http://www.w3.org/1999/xlink">
	<!ENTITY st0 "fill:#A33CCC;">
]>
<svg version="1.1" xmlns:x="&ns_extend;" xmlns:i="&ns_ai;" xmlns="&ns_svg;" xmlns:xlink="&ns_xlink;" x="0px" y="0px" width="100px" height="100px" viewBox="0 0 100 100" style="enable-background:new 0 0 100 100;" xml:space="preserve">
<switch><foreignObject requiredExtensions="&ns_ai;" x="0" y="0" width="1" height="1"><i:pgfRef xlink:href="#adobe_illustrator_pgf"></i:pgfRef></foreignObject>
<g i:extraneous="self"><g id="Layer_1"><rect x="8" y="8" style="&st0;" width="84" height="64"/><path style="fill:none;stroke:#006633;stroke-width:5;" d="M10,90c30-30,60,20,85-5"/></g></g></switch>
<i:pgf id="adobe_illustrator_pgf"><![CDATA[eJzsvemSHLeRNfo/zfodcn7ImlczmQXsAPl9]]></i:pgf></svg>"##).into_bytes()));
    out.push(("inkscape", format!(r##"<?xml version="1.0" encoding="UTF-8" standalone="no"?>
<svg xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:cc="http://creativecommons.org/ns#" xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:svg="http://www.w3.org/2000/svg" xmlns="http://www.w3.org/2000/svg" xmlns:sodipodi="http://sodipodi.sourceforge.net/DTD/sodipodi-0.dtd" xmlns:inkscape="http://www.inkscape.org/namespaces/inkscape"
   width="60mm" height="40mm" viewBox="0 0 60 40" version="1.1" id="svg8" inkscape:version="1.0" sodipodi:docname="x.svg"><defs id="defs2"><inkscape:path-effect effect="spiro" id="path-effect833"/></defs>
  <sodipodi:namedview id="base" pagecolor="#ffffff" inkscape:zoom="0.35"/><metadata id="metadata5"><rdf:RDF><cc:Work rdf:about=""><dc:format>image/svg+xml</dc:format></cc:Work></rdf:RDF></metadata>
  <g inkscape:label="Layer 1" inkscape:groupmode="layer" id="layer1" transform="translate(-10,-7)"><svg:path style="fill:#3465a4;stroke:#000000;stroke-width:0.264583px;stroke-linecap:butt" d="m 14,12 h 30 l 15,12 -20,18 z" id="path1" sodipodi:nodetypes="ccccc"/>
  <g inkscape:groupmode="layer" style="display:none"><rect width="99" height="99"/></g></g></svg>"##).into_bytes()));

    // -- sizes -------------------------------------------------------------------------
    out.push(("units", br##"<svg xmlns="http://www.w3.org/2000/svg" width="3in" height="50mm"><rect x="5mm" y=".1in" width="2cm" height="36pt" fill="#a50"/><rect x="50%" y="10%" width="25%" height="4em" fill="#05a" font-size="10"/><circle cx="1in" cy="3pc" r="5%" fill="#0a58" stroke="#000" stroke-width="1mm"/><rect x="40mm" y="30mm" width="3ex" height="12px" fill="red"/></svg>"##.to_vec()));
    out.push(("view_box_alone", head("viewBox=\"0 0 100 100\"").into_bytes()));
    out.push(("no_size_at_all", head("").into_bytes()));
    out.push(("percentages", head("width=\"100%\" height=\"100%\" viewBox=\"-10 -10 120 120\"").into_bytes()));
    out.push(("one_side", head("width=\"250\" viewBox=\"0 0 100 80\"").into_bytes()));
    out.push(("not_its_shape", head("width=\"300\" height=\"120\" viewBox=\"0 0 100 100\" preserveAspectRatio=\"xMaxYMin meet\"").into_bytes()));
    out.push(("cut_to_its_shape", head("width=\"300\" height=\"120\" viewBox=\"0 0 100 100\" preserveAspectRatio=\"xMidYMid slice\"").into_bytes()));
    out.push(("far_away", format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"200\" height=\"200\" viewBox=\"500000 4000000 1000 1000\"><path d=\"M500100 4000100l700 90 40 610-650 90z\" fill=\"#396\" stroke=\"#000\" stroke-width=\"20\"/><circle cx=\"500500\" cy=\"4000500\" r=\"150\" fill=\"#fc0\"/></svg>").into_bytes()));
    out.push(("very_small_units", format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"200\" height=\"200\" viewBox=\"0 0 .01 .01\"><path d=\"M.001 .001h.008v.007z\" fill=\"#936\" stroke=\"#000\" stroke-width=\".0003\"/></svg>").into_bytes()));
    out.push(("icon", icon()));
    out
}

/// The drawings with text.
pub fn with_text() -> Vec<Drawing> {
    let mut out: Vec<Drawing> = Vec::new();
    let mut put = |name: &'static str, w: u32, h: u32, body: &str| out.push((name, svg(w, h, body).into_bytes()));
    put("text", 360, 260, r##"<g font-size="24"><text x="10" y="30" font-family="Arial">Plain Arial, AVAWA fi</text><text x="10" y="60" font-family="Times New Roman, serif" font-style="italic">Times italic</text>
        <text x="10" y="90" font-family="'Courier New', monospace" font-weight="bold">Courier bold</text><text x="10" y="120" font-family="sans-serif" fill="none" stroke="#c00">sans outline</text>
        <text x="10" y="150" font-family="serif" fill="#06c" opacity=".6">serif &amp; &lt;tags&gt;</text><text x="10" y="180">no family</text><text x="10" y="210" font-family="Segoe UI" font-weight="600" font-size="18px">Segoe UI semibold</text>
        <text x="10" y="240" font-family="Verdana" font-size="9">Small Verdana 9: the quick brown fox jumps over the lazy dog</text></g>"##);
    put("text_places", 360, 240, r##"<path d="M180 0V240" stroke="#ccc"/><g font-family="Arial" font-size="20"><text x="180" y="30" text-anchor="start">start</text><text x="180" y="55" text-anchor="middle">middle</text><text x="180" y="80" text-anchor="end">end</text>
        <text x="20" y="120">one <tspan fill="red" font-weight="bold">two</tspan> <tspan dy="-8" font-size="12">up</tspan><tspan dy="8"> down</tspan> <tspan x="200" y="130">there</tspan></text>
        <text x="20 40 60 85" y="160 165 170" rotate="0 20 40">spread</text><text x="150" y="165" letter-spacing="4" word-spacing="10">wide words</text><text x="20" y="200" text-decoration="underline">under</text><text x="100" y="200" text-decoration="line-through overline">through</text>
        <text x="200" y="200" textLength="140" lengthAdjust="spacingAndGlyphs">stretched</text><text x="20" y="230" xml:space="preserve">  kept   spaces</text></g>"##);
    put("text_on_a_path", 360, 200, r##"<defs><path id="p" d="M20 120C100 20 220 200 340 80"/></defs><use xlink:href="#p" fill="none" stroke="#aaa"/><text font-family="Georgia" font-size="22" fill="#205"><textPath xlink:href="#p" startOffset="5%">Words that follow a path, all the way</textPath></text>"##);
    put("text_missing_font", 360, 120, r##"<text x="10" y="40" font-family="No Such Font At All" font-size="26">a missing font</text><text x="10" y="80" font-family="No Such Font, Tahoma" font-size="26">then Tahoma</text><text x="10" y="110" font-family="Nor This, monospace" font-size="20">then monospace</text>"##);
    put("text_other_letters", 360, 220, r##"<g font-family="Arial" font-size="26"><text x="10" y="40">漢字 かな 한국어</text><text x="10" y="80">Привет Ελλάδα</text><text x="350" y="120" text-anchor="end">العربية שלום</text><text x="10" y="160">हिन्दी ไทย</text><text x="10" y="205">🙂 🚀 ❤ ok</text></g>"##);
    put("text_as_a_clip", 320, 140, r##"<defs><clipPath id="c"><text x="10" y="90" font-family="Arial Black, Arial" font-weight="900" font-size="80">CLIP</text></clipPath><linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient></defs><rect width="320" height="140" fill="url(#g)" clip-path="url(#c)"/><text x="10" y="130" font-size="20" fill="url(#g)" font-family="Arial">filled with a gradient</text>"##);
    put("chart", 800, 500, &chart_body());
    out
}

/// Every drawing.
pub fn all(p: &Pictures) -> Vec<Drawing> {
    let mut all = without_text(p);
    all.extend(with_text());
    all
}

/// An ordinary icon of 2 KB, 24 x 24.
pub fn icon() -> Vec<u8> {
    let mut s = String::from("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"#1f2937\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\">\n");
    s.push_str("<circle cx=\"12\" cy=\"12\" r=\"3\" fill=\"#f59e0b\"/>\n<path d=\"M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1 0 2.83 2 2 0 0 1-2.83 0l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-2 2 2 2 0 0 1-2-2v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83 0 2 2 0 0 1 0-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1-2-2 2 2 0 0 1 2-2h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 0-2.83 2 2 0 0 1 2.83 0l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 2-2 2 2 0 0 1 2 2v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 0 2 2 0 0 1 0 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 2 2 2 2 0 0 1-2 2h-.09a1.65 1.65 0 0 0-1.51 1z\"/>\n");
    for i in 0..9 {
        let _ = writeln!(s, "<path d=\"M{}.5 {}.25l1.5 1.5-1.5 1.5\" stroke-width=\".5\" stroke=\"#{:02x}8099\"/>", 3 + i * 2, 4 + i, 40 + i * 20);
    }
    s.push_str("</svg>\n");
    s.into_bytes()
}

fn chart_body() -> String {
    let mut c = Chance(3);
    let mut s = String::from("<style>.t{font-family:Arial,sans-serif;font-size:12px;fill:#333}.g{stroke:#ddd}</style><rect width=\"800\" height=\"500\" fill=\"#fff\"/><defs><clipPath id=\"area\"><rect x=\"60\" y=\"40\" width=\"700\" height=\"400\"/></clipPath></defs>\n");
    let _ = write!(s, "<text x=\"400\" y=\"25\" text-anchor=\"middle\" class=\"t\" style=\"font-size:18px;font-weight:bold\">Rainfall by month, 2010 to 2025</text>");
    for i in 0..=10 {
        let y = 440 - i * 40;
        let _ = write!(s, "<path class=\"g\" d=\"M60 {y}.5H760\"/><text class=\"t\" x=\"52\" y=\"{}\" text-anchor=\"end\">{}</text>", y + 4, i * 20);
    }
    for (i, m) in ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().enumerate() {
        let x = 60.0 + 700.0 / 12.0 * (i as f64 + 0.5);
        let h = c.at(40.0, 300.0);
        let _ = write!(s, "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"36\" height=\"{h:.1}\" fill=\"#4e79a7\" fill-opacity=\".55\"/><text class=\"t\" x=\"{x:.1}\" y=\"458\" text-anchor=\"middle\">{m}</text>", x - 18.0, 440.0 - h);
    }
    for (j, colour) in ["#f28e2b", "#e15759", "#76b7b2", "#59a14f"].iter().enumerate() {
        let _ = write!(s, "<g clip-path=\"url(#area)\"><path fill=\"none\" stroke=\"{colour}\" stroke-width=\"1.8\" stroke-linejoin=\"round\" d=\"M60 {:.1}", c.at(100.0, 400.0));
        for i in 1..=350 {
            let _ = write!(s, "L{} {:.2}", 60 + i * 2, 240.0 + 110.0 * (i as f64 / (17.0 + j as f64 * 5.0)).sin() + c.at(-25.0, 25.0));
        }
        let _ = write!(s, "\"/></g><rect x=\"{}\" y=\"474\" width=\"14\" height=\"10\" fill=\"{colour}\"/><text class=\"t\" x=\"{}\" y=\"484\">Station {}</text>", 100 + j * 160, 120 + j * 160, j + 1);
    }
    s
}

/// A chart with text, 800 x 500.
pub fn chart() -> Vec<u8> {
    svg(800, 500, &chart_body()).into_bytes()
}

/// A map: coasts and borders of many points, thousands of roads and houses,
/// about `mb` megabytes of text.
pub fn map(mb: f64) -> Vec<u8> {
    let mut c = Chance(11);
    let mut s = String::with_capacity((mb * 1.1e6) as usize);
    s.push_str("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1200\" height=\"900\" viewBox=\"0 0 1200 900\"><rect width=\"1200\" height=\"900\" fill=\"#aad3df\"/>\n");
    let most = (mb * 1e6) as usize;
    // Lands: closed outlines that wander.
    s.push_str("<g stroke=\"#8a6\" stroke-width=\".6\" stroke-linejoin=\"round\">\n");
    while s.len() < most * 45 / 100 {
        let (cx, cy, r) = (c.at(0.0, 1200.0), c.at(0.0, 900.0), c.at(20.0, 220.0));
        let n = c.at(200.0, 2600.0) as usize;
        let (a, b, d) = (c.at(0.05, 0.3), c.at(0.0, 6.0), c.at(3.0, 9.0).floor());
        let _ = write!(s, "<path fill=\"#{:02x}{:02x}{:02x}\" d=\"M", 220 + c.next() % 30, 225 + c.next() % 28, 190 + c.next() % 40);
        for i in 0..n {
            let t = i as f64 / n as f64 * std::f64::consts::TAU;
            let r = r * (1.0 + a * (t * d + b).sin() + c.at(-0.012, 0.012));
            let _ = write!(s, "{:.2},{:.2} ", cx + r * t.cos(), cy + r * t.sin());
        }
        s.push_str("z\"/>\n");
    }
    s.push_str("</g><g fill=\"none\" stroke-linecap=\"round\" stroke-linejoin=\"round\">\n");
    while s.len() < most * 80 / 100 {
        let (mut x, mut y, mut t) = (c.at(0.0, 1200.0), c.at(0.0, 900.0), c.at(0.0, 6.28));
        let (w, colour) = [(0.5, "#fff"), (0.8, "#bbb"), (1.6, "#f7fabf"), (2.4, "#f9b29c")][(c.next() % 11).min(3) as usize];
        let _ = write!(s, "<path stroke=\"{colour}\" stroke-width=\"{w}\" d=\"M{x:.2} {y:.2}");
        for _ in 0..(c.next() % 24 + 4) {
            t += c.at(-0.5, 0.5);
            let (px, py) = (x, y);
            x += t.cos() * 9.0;
            y += t.sin() * 9.0;
            let _ = write!(s, "C{:.2} {:.2} {:.2} {:.2} {x:.2} {y:.2}", px + c.at(0.0, 3.0), py + c.at(0.0, 3.0), x - c.at(0.0, 3.0), y - c.at(0.0, 3.0));
        }
        s.push_str("\"/>\n");
    }
    s.push_str("</g><g fill=\"#d9d0c9\" stroke=\"#b8a99c\" stroke-width=\".3\">\n");
    while s.len() < most {
        let (x, y, w, h, k) = (c.at(0.0, 1200.0), c.at(0.0, 900.0), c.at(1.0, 5.0), c.at(1.0, 5.0), c.at(-0.4, 0.4));
        let _ = writeln!(s, "<path d=\"M{x:.2} {y:.2}l{w:.2} {:.2} {:.2} {h:.2} {:.2} {:.2}z\"/>", w * k, -h * k, -w, -w * k);
    }
    s.push_str("</g></svg>\n");
    s.into_bytes()
}

/// A drawing full of filters, 1200 x 800: 40 cards with shadows, glows and
/// see-through groups over a turbulent ground.
pub fn filters() -> Vec<u8> {
    let mut c = Chance(5);
    let mut s = String::from("<defs><filter id=\"sh\" x=\"-20%\" y=\"-20%\" width=\"140%\" height=\"150%\"><feDropShadow dx=\"3\" dy=\"5\" stdDeviation=\"5\" flood-opacity=\".5\"/></filter><filter id=\"gl\" x=\"-50%\" y=\"-50%\" width=\"200%\" height=\"200%\"><feGaussianBlur stdDeviation=\"6\" result=\"b\"/><feMerge><feMergeNode in=\"b\"/><feMergeNode in=\"SourceGraphic\"/></feMerge></filter><filter id=\"gr\" x=\"0\" y=\"0\" width=\"1\" height=\"1\"><feTurbulence type=\"fractalNoise\" baseFrequency=\".02\" numOctaves=\"2\"/><feColorMatrix type=\"saturate\" values=\".2\"/></filter><linearGradient id=\"lg\" x2=\"0\" y2=\"1\"><stop offset=\"0\" stop-color=\"#fff\"/><stop offset=\"1\" stop-color=\"#cdf\"/></linearGradient></defs><rect width=\"1200\" height=\"800\" filter=\"url(#gr)\"/>");
    for i in 0..40 {
        let (x, y) = (20 + i % 8 * 147, 20 + i / 8 * 155);
        let _ = write!(s, "<g filter=\"url(#sh)\"><rect x=\"{x}\" y=\"{y}\" width=\"125\" height=\"130\" rx=\"12\" fill=\"url(#lg)\"/><path d=\"M{} {}h90v8h-90zm0 18h70v8h-70z\" fill=\"#89a\"/></g><circle cx=\"{}\" cy=\"{}\" r=\"22\" fill=\"#{:02x}6{:x}c\" filter=\"url(#gl)\"/><g opacity=\".7\"><rect x=\"{}\" y=\"{}\" width=\"50\" height=\"12\" fill=\"#345\"/></g>",
            x + 15, y + 85, x + 40, y + 40, 60 + c.next() % 190, c.next() % 16, x + 65, y + 110);
    }
    svg(1200, 800, &s).into_bytes()
}
