//! PDF pages with a little of everything, for tests of how a page is drawn (P6-L11): each number
//! gives another one, the same every time.

#![allow(dead_code)]

/// A document of one page of 612 x 792 points. `resources`: what its dictionary has;
/// `objects`: the 5th and those after it.
pub fn document(content: &str, resources: &str, objects: &[String]) -> Vec<u8> {
    let mut all = vec![
        "<</Type/Catalog/Pages 2 0 R>>".to_string(),
        "<</Type/Pages/Kids[3 0 R]/Count 1>>".into(),
        format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents 4 0 R/Resources<<{resources}>>>>"),
        stream("", content),
    ];
    all.extend_from_slice(objects);
    let (mut out, mut places) = (String::from("%PDF-1.4\n"), String::new());
    for (i, said) in all.iter().enumerate() {
        places += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{said}\nendobj\n", i + 1);
    }
    let (table, n) = (out.len(), all.len() + 1);
    out += &format!("xref\n0 {n}\n0000000000 65535 f \n{places}trailer\n<</Size {n}/Root 1 0 R>>\nstartxref\n{table}\n%%EOF\n");
    out.into_bytes()
}

fn stream(said: &str, data: &str) -> String {
    format!("<<{said}/Length {}>>\nstream\n{data}\nendstream", data.len())
}

/// `n` curves over all of the page, which vello has to draw.
pub fn curves(n: usize) -> String {
    let curve = |i: usize| {
        let [a, b, c, d] = [37, 11, 29, 71].map(|n| i * n % 612);
        let [e, f, g, h] = [53, 17, 31, 91].map(|n| i * n % 792);
        format!("{a} {e} m {b} {f} {c} {g} {d} {h} c S\n")
    };
    (0..n).map(curve).collect()
}

/// `n` pictures of `side` x `side` pixels one below the other over the width of the page, one in
/// five of them damaged, and words and rectangles that begin on one and end beside it.
pub fn photos(n: usize, side: usize) -> Vec<u8> {
    let r = &mut Dice(n as u64);
    let (mut content, mut names, mut objects) = (String::new(), String::new(), Vec::new());
    let high = 792.0 / n as f64;
    for i in 0..n {
        let y = i as f64 * high;
        content += &format!("0.2 0.3 {:.1} rg 5 {y:.2} 80 9.3 re f BT /F 13 Tf 20 {:.2} Td (Under picture {i}) Tj ET\n", i as f64 / n as f64, y + 20.0);
        content += &format!("q {:.2} 0 {:.2} {:.2} 30 {:.2} cm /I{i} Do Q\nBT /F 13 Tf 20 {:.2} Td (Over picture {i}) Tj ET\n", r.at(200.0, 500.0), r.at(-20.0, 20.0), high * 0.9, y + 4.0, y + 40.0);
        names += &format!("/I{i} {} 0 R", 5 + i);
        let (said, bytes) = match i % 5 {
            1 => ("/BitsPerComponent 8/ColorSpace/DeviceGray/Filter/ASCIIHexDecode", side * side),
            2 => ("/BitsPerComponent 1/ImageMask true/Filter/ASCIIHexDecode", side.div_ceil(8) * side),
            3 => ("/BitsPerComponent 8/ColorSpace/DeviceRGB/Filter[/ASCIIHexDecode/DCTDecode]", 100),
            _ => ("/BitsPerComponent 8/ColorSpace/DeviceRGB/Filter/ASCIIHexDecode", side * side * 3),
        };
        objects.push(stream(&format!("/Type/XObject/Subtype/Image/Width {side}/Height {side}{said}"), &r.hex(bytes)));
    }
    let resources = format!("/Font<</F<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>>>/XObject<<{names}>>");
    document(&content, &resources, &objects)
}

/// Pages with one thing at the top that is blended in another way, each another, and half-clear
/// curves and turned words below: vello rounds all of such a page otherwise.
pub fn blended() -> Vec<(&'static str, Vec<u8>)> {
    let r = &mut Dice(5);
    let below: String = (0..60).map(|i| format!("{:.2} 0.4 {:.2} rg BT /F 12 Tf 0.995 0.0998 -0.0998 0.995 {} {}.3 Tm (Turned a little, line {i}) Tj ET\n", r.at(0.0, 1.0), r.at(0.0, 1.0), 40 + i % 7 * 50, 15 + i * 10)).collect();
    let below = format!("/A gs 0.7 0.2 0.4 RG 0.8 w\n{}{below}", curves(30));
    let picture = |said: &str, data: &str| stream(&format!("/Type/XObject/Subtype/Image/Width 16/Height 16/Filter/ASCIIHexDecode{said}"), data);
    let rgb = "/BitsPerComponent 8/ColorSpace/DeviceRGB";
    let ramp = "<</FunctionType 2/Domain[0 1]/C0[1 0.8 0]/C1[0.1 0 0.6]/N 1>>";
    let resources = format!("/Font<</F<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>>>/ExtGState<</M<</BM/Multiply/ca 0.6>>/N<</BM/Normal/ca 1>>/A<</ca 0.5/CA 0.5>>>>\
        /Pattern<</P 5 0 R/Q<</PatternType 2/Shading<</ShadingType 3/ColorSpace/DeviceRGB/Coords[80 750 5 200 750 40]/Function{ramp}>>>>>>/XObject<</I 6 0 R/S 7 0 R/B 8 0 R>>");
    let objects = [
        stream("/Type/Pattern/PatternType 1/PaintType 1/TilingType 1/BBox[0 0 8 8]/XStep 8/YStep 8/Resources<<>>", "0.9 0.5 0 rg 0 0 4 4 re f"),
        picture(rgb, &r.hex(16 * 16 * 3)),
        picture("/BitsPerComponent 1/ImageMask true", &r.hex(32)),
        picture(&format!("{rgb}/SMask 9 0 R"), &r.hex(16 * 16 * 3)),
        stream("/Type/XObject/Subtype/Image/Width 5/Height 5/BitsPerComponent 8/ColorSpace/DeviceGray/Filter/ASCIIHexDecode", &r.hex(25)),
    ];
    let shape = "60 740 m 300 740 l 300 758 l 60 757 l h f";
    let of = |top: &str| document(&format!("q /M gs 1 0.95 0.2 rg {top} Q\n{below}"), &resources, &objects);
    vec![
        ("path", of(shape)),
        ("rectangle", of("60 740 240 18 re f")),
        ("line", of("9 w 60 740 m 300 758 l S")),
        ("letters", of("BT /F 14 Tf 60 743 Td (The first line) Tj ET")),
        ("letters as lines", of("BT /F 14 Tf 1 Tr 60 743 Td (The first line) Tj ET")),
        ("tiles", of(&format!("/Pattern cs /P scn {shape}"))),
        ("shading", of(&format!("/Pattern cs /Q scn {shape}"))),
        ("letters of tiles", of("/Pattern cs /P scn BT /F 14 Tf 60 743 Td (The first line) Tj ET")),
        ("picture", of("90 0 0 30 60 740 cm /I Do")),
        ("picture with clear parts", of("90 0 0 30 60 740 cm /B Do")),
        ("stencil", of("90 0 0 30 60 740 cm /S Do")),
        ("stencil of tiles", of("/Pattern cs /P scn 90 0 0 30 60 740 cm /S Do")),
        ("group", of("/N gs")),
    ]
}

/// `n` rectangles over the page with a soft mask of its own each, as programs write a gradient
/// with opacity.
pub fn masks(n: usize) -> Vec<u8> {
    let (mut content, mut states, mut objects) = (String::new(), String::new(), Vec::new());
    let high = 740.0 / n.div_ceil(10) as f64;
    for i in 0..n {
        let (x, y) = (20 + i % 10 * 57, 20.0 + (i / 10) as f64 * high);
        let ramp = format!("/Shading<</K<</ShadingType 2/ColorSpace/DeviceGray/Coords[{x} 0 {} 0]/Extend[true true]/Function<</FunctionType 2/Domain[0 1]/C0[1]/C1[0.1]/N 1>>>>>>", x + 50);
        objects.push(stream(&format!("/Type/XObject/Subtype/Form/BBox[0 0 612 792]/Group<</S/Transparency/CS/DeviceGray>>/Resources<<{ramp}>>"), "/K sh"));
        states += &format!("/G{i}<</SMask<</S/Luminosity/G {} 0 R>>>>", 5 + i);
        content += &format!("q /G{i} gs 0.{} 0.4 0.7 rg {x} {y:.2} 50 {:.2} re f Q\n", i % 10, high * 0.8);
    }
    document(&content, &format!("/ExtGState<<{states}>>"), &objects)
}

/// A rectangle at the top under a mask of `n` groups that have a mask of `n` groups themselves, and
/// so on, `deep` masks in all, and 20,000 curves below.
pub fn deep_masks(deep: usize, n: usize) -> Vec<u8> {
    let form = |side: [usize; 2], has: &str, body: &str| {
        let [w, h] = side;
        stream(&format!("/Type/XObject/Subtype/Form/BBox[0 0 {w} {h}]/Group<</S/Transparency/CS/DeviceRGB>>/Resources<<{has}>>"), body)
    };
    let state = |i: usize| format!("/ExtGState<</G<</SMask<</S/Luminosity/G {i} 0 R>>>>>>");
    let page = [612, 792];
    let mut objects = vec![form([20, 20], "", "1 g 0 0 15 15 re f 0.5 g 5 5 3 3 re f"), form(page, "", "0.8 g 0 0 612 792 re f")];
    let groups: String = (0..n).map(|i| format!("q 1 0 0 1 {} {} cm /F Do Q\n", i * 25 % 590, 740 + i % 2 * 22)).collect();
    for i in 1..deep {
        objects.push(form(page, &format!("/XObject<</F 5 0 R>>{}", state(5 + i)), &format!("/G gs {groups}")));
    }
    let content = format!("q /G gs 1 0 0 rg 20 740 500 45 re f Q\n1 0 0 1 0 -60 cm 0.3 0.4 0.7 RG\n{}", curves(20_000));
    document(&content, &state(5 + deep), &objects)
}

/// Half-clear shadings as large as the page, `n` of them, whose pixels are made one by one, put down
/// as they are and, with `turned`, as the colour of turned paths too.
pub fn shadings(n: usize, turned: bool) -> Vec<u8> {
    let (mut content, mut shadings, mut patterns) = (format!("{}/A gs /Pattern cs\n", curves(30)), String::new(), String::new());
    for i in 0..n {
        content += &format!("q 1 0 0 1 {i} 0 cm /S{i} sh Q\n");
        if turned {
            content += &format!("q 0.9 0.1 -0.1 0.9 40 9 cm /P{i} scn 0 0 m 500 {} l 300 700 l h f Q\n", 90 * i);
        }
        let shading = format!("<</ShadingType 1/ColorSpace/DeviceRGB/Matrix[{} 0 0 792 0 0]/Function 5 0 R>>", 612 + i);
        patterns += &format!("/P{i}<</PatternType 2/Shading{shading}>>");
        shadings += &format!("/S{i} {shading}");
    }
    let colours = stream("/FunctionType 4/Domain[0 1 0 1]/Range[0 1 0 1 0 1]", "{ 2 copy mul 3 1 roll }");
    document(&content, &format!("/ExtGState<</A<</ca 0.4>>>>/Shading<<{shadings}>>/Pattern<<{patterns}>>"), &[colours])
}

/// Tiles as large as the page with one path of `n` lines all over it: with 30,000, at 4000 x 5176,
/// more than is drawn at once with any memory. Only a rectangle at the top has them.
pub fn full_tiles(n: usize) -> Vec<u8> {
    let r = &mut Dice(7);
    let lines: String = (0..n).map(|_| format!("{} {} m {} {} l ", r.below(612), r.below(792), r.below(612), r.below(792))).collect();
    let tile = stream("/Type/Pattern/PatternType 1/PaintType 1/TilingType 1/BBox[0 0 612 792]/XStep 612/YStep 792/Resources<<>>", &format!("0.05 w {lines} S"));
    let content = format!("{}/Pattern cs /P scn 0 0 612 780 re f 1 0 0 rg 100 100 200 50 re f", curves(30));
    document(&content, "/Pattern<</P 5 0 R>>", &[tile])
}

struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % n
    }
    /// From `a` to `b`.
    fn at(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.below(100_000) as f64 / 100_000.0
    }
    fn one<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.below(of.len())]
    }
    fn hex(&mut self, n: usize) -> String {
        (0..n).map(|_| format!("{:02x}", self.below(256))).collect::<String>() + ">"
    }
}

/// Page `seed`: letters upright, turned and as lines, rectangles, curves, dashes, gradients,
/// tiles, pictures, stencils, masks, groups, blends and clips in clips; `more` before all that.
#[rustfmt::skip]
pub fn page(seed: u64, more: &str) -> Vec<u8> {
    let r = &mut Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let ramp = "<</FunctionType 2/Domain[0 1]/C0[1 0.8 0]/C1[0.1 0 0.6]/N 1>>";
    let grey = "/Shading<</K<</ShadingType 2/ColorSpace/DeviceGray/Coords[0 0 612 700]/Extend[true true]/Function<</FunctionType 2/Domain[0 1]/C0[0]/C1[1]/N 1>>>>>>";
    let form = |space: &str, has: &str, body: &str| stream(&format!("/Type/XObject/Subtype/Form/BBox[0 0 612 792]/Group<</S/Transparency/CS/{space}>>/Resources<<{has}>>"), body);
    let picture = |said: &str, data: &str| stream(&format!("/Type/XObject/Subtype/Image/Width 16/Height 16/Filter/ASCIIHexDecode{said}"), data);
    let tile = format!("/Type/Pattern/PatternType 1/PaintType 1/TilingType 1/BBox[0 0 8 8]/XStep {}/YStep 8/Matrix[{} {} {} {} 3 5]/Resources<<>>",
        8 + r.below(3), r.at(0.5, 2.0), r.at(-0.3, 0.3), r.at(-0.3, 0.3), r.at(0.5, 2.0));
    let objects = [
        form("DeviceGray", grey, "/K sh 0.5 g 100 100 300 300 re f"),
        stream(&tile, "0.9 0.5 0 rg 0 0 4 4 re f 0 0.4 0.4 rg 4 4 4 4 re f"),
        form("DeviceRGB", "", "1 0 0 rg 100 100 200 400 re f 0 0 1 RG 5 w 50 50 m 500 700 l S 0 1 0 rg 150 300 m 400 600 500 200 300 90 c f"),
        picture("/BitsPerComponent 8/ColorSpace/DeviceRGB", &r.hex(16 * 16 * 3)),
        picture("/BitsPerComponent 1/ImageMask true", &r.hex(32)),
        "<</Type/Font/Subtype/Type3/FontBBox[0 0 1000 1000]/FontMatrix[0.001 0 0 0.001 0 0]/CharProcs<</a 11 0 R>>/Encoding<</Differences[97/a]>>/FirstChar 97/LastChar 97/Widths[1000]/Resources<<>>>>".into(),
        stream("", "1000 0 0 0 1000 1000 d1 100 0 600 700 re f 200 200 m 900 900 l 900 100 l f"),
    ];
    let resources = format!("/Font<</F<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>/T<</Type/Font/Subtype/Type1/BaseFont/Times-Italic>>/Y 10 0 R>>\
        /ExtGState<</G0<</ca 0.5/CA 0.6>>/G1<</BM/Multiply/ca 0.8>>/G2<</SMask<</S/Luminosity/G 5 0 R>>>>/G3<</SMask/None/ca 1/CA 1/BM/Normal>>/G4<</BM/Difference>>>>\
        /Pattern<</P 6 0 R/Q<</PatternType 2/Shading<</ShadingType 3/ColorSpace/DeviceRGB/Coords[300 400 {} 310 420 {}]/Extend[true true]/Function{ramp}>>>>>>\
        /Shading<</S0<</ShadingType 2/ColorSpace/DeviceRGB/Coords[40 40 {} {}]/Extend[true true]/Function{ramp}>>/S1<</ShadingType 3/ColorSpace/DeviceRGB/Coords[300 400 5 350 300 {}]/Extend[true true]/Function{ramp}>>>>\
        /XObject<</X 7 0 R/I 8 0 R/M 9 0 R>>", r.at(1.0, 50.0), r.at(60.0, 300.0), r.at(50.0, 600.0), r.at(50.0, 700.0), r.at(50.0, 400.0));
    let mut out = more.to_string();
    // (Clips that aren't ended yet.)
    let mut open = 0;
    for _ in 0..40 + r.below(200) {
        let (x, y) = (r.at(-50.0, 620.0), r.at(-50.0, 800.0));
        let large = if r.below(3) == 0 { 1.0 } else { 0.1 };
        let (w, h) = (r.at(1.0, 400.0) * large, r.at(1.0, 400.0) * large);
        if r.below(3) == 0 {
            out += &format!("{:.2} {:.2} {:.2} rg {:.2} {:.2} {:.2} RG\n", r.at(0.0, 1.0), r.at(0.0, 1.0), r.at(0.0, 1.0), r.at(0.0, 1.0), r.at(0.0, 1.0), r.at(0.0, 1.0));
        }
        out += &match r.below(20) {
            0 | 1 => format!("{x:.3} {y:.3} {w:.3} {h:.3} re f\n"),
            2 => format!("{:.2} w {x:.3} {y:.3} {w:.3} {h:.3} re S\n", r.at(0.1, 6.0)),
            3 | 4 => format!("{:.2} w {x:.3} {y:.3} m {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c {}\n", r.at(0.1, 12.0), r.at(0.0, 600.0), r.at(0.0, 800.0), x + w, y + h,
                r.at(0.0, 600.0), r.at(0.0, 800.0), r.one(&["S", "f", "b", "f*"])),
            5 => format!("[{:.1} {:.1}] 0 d {x:.3} {y:.3} m {:.3} {:.3} l S [] 0 d\n", r.at(1.0, 9.0), r.at(1.0, 5.0), x + w, y - h),
            6 => format!("BT /F {:.1} Tf {x:.3} {y:.3} Td (Quick fox {seed}) Tj ET\n", r.at(4.0, 60.0)),
            7 => {
                let (sin, cos) = r.at(0.0, 6.3).sin_cos();
                format!("BT /T 12 Tf {cos:.4} {sin:.4} {:.4} {cos:.4} {x:.1} {y:.1} Tm (Rotated words) Tj ET\n", -sin)
            }
            8 => format!("BT /T 12 Tf 0 1 -1 0 {x:.0} {y:.0} Tm (Upright words here) Tj ET\n"),
            9 => format!("BT /F {:.1} Tf 1 Tr {x:.2} {y:.2} Td (Lines) Tj 0 Tr ET\n", r.at(10.0, 90.0)),
            10 => format!("q {x:.2} {y:.2} {w:.2} {h:.2} re W n /{} sh Q\n", r.one(&["S0", "S1"])),
            11 => format!("/Pattern cs /{} scn {x:.2} {y:.2} {w:.2} {h:.2} re f 0 g\n", r.one(&["P", "Q"])),
            12 => format!("/Pattern cs /{} scn {x:.2} {y:.2} m {:.2} {y:.2} l {x:.2} {:.2} l f 0 g\n", r.one(&["P", "Q"]), x + w, y + h),
            13 => format!("/{} gs\n", r.one(&["G0", "G1", "G2", "G3", "G3", "G3", "G4"])),
            14 if open < 6 => {
                open += 1;
                format!("q {x:.2} {y:.2} {:.2} {:.2} re W n\n", w * 8.0, h * 8.0)
            }
            15 if open < 6 => {
                open += 1;
                format!("q {x:.2} {y:.2} m {:.2} {y:.2} {:.2} {:.2} {x:.2} {:.2} c h W n\n", x + w * 9.0, x + w * 4.0, y + h * 9.0, y + h * 7.0)
            }
            14..=16 if open > 0 => {
                open -= 1;
                "Q\n".into()
            }
            14..=17 => format!("q {:.4} 0 0 {:.4} {x:.2} {y:.2} cm /X Do Q\n", r.at(0.1, 1.5), r.at(0.1, 1.5)),
            18 => format!("q {w:.2} {:.2} {:.2} {h:.2} {x:.2} {y:.2} cm /{} Do Q\n", r.at(-9.0, 9.0), r.at(-9.0, 9.0), r.one(&["I", "M"])),
            _ => format!("BT /Y {:.1} Tf {x:.2} {y:.2} Td (aaa) Tj ET\n", r.at(4.0, 40.0)),
        };
    }
    out += &"Q ".repeat(open);
    document(&out, &resources, &objects)
}
