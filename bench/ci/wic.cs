// Windows' own codecs for bench/ci/speed.py, called through .NET's WPF; the script compiles it with the compiler that every Windows has.
// (PowerShell would count its own start. WPF keeps what it has opened by its name: without IgnoreImageCache the second time took 1 ms.)
//     wic convert IN OUT.png|OUT.jpg QUALITY WIDTH    (WIDTH 0: as it is)
//     wic folder IN OUT QUALITY                       every file, on all cores
//     wic decode whole|screen SAMPLES|- FILE|FOLDER   milliseconds as JSON: a file the second time, or all of a folder once; SAMPLES gets every 16th pixel
using System;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Threading.Tasks;
using System.Windows.Media;
using System.Windows.Media.Imaging;

class Wic {
    const BitmapCreateOptions Plain = BitmapCreateOptions.IgnoreColorProfile | BitmapCreateOptions.IgnoreImageCache;

    static BitmapSource Open(string file, int width) {
        var uri = new Uri(Path.GetFullPath(file));
        if (width == 0) return BitmapDecoder.Create(uri, Plain | BitmapCreateOptions.PreservePixelFormat, BitmapCacheOption.None).Frames[0];
        var b = new BitmapImage();
        b.BeginInit();
        b.CreateOptions = Plain;
        b.CacheOption = BitmapCacheOption.OnLoad;
        b.DecodePixelWidth = width;     // (The codec may then give less.)
        b.UriSource = uri;
        b.EndInit();
        return b;
    }

    static void Save(string from, string to, int quality, int width) {
        BitmapEncoder e = new JpegBitmapEncoder { QualityLevel = quality };
        if (to.EndsWith(".png")) e = new PngBitmapEncoder();
        e.Frames.Add(BitmapFrame.Create(Open(from, width), null, null, null));
        using (var f = File.Create(to)) e.Save(f);
    }

    static int Main(string[] a) {
        if (a[0] == "convert") { Save(a[1], a[2], int.Parse(a[3]), int.Parse(a[4])); return 0; }
        if (a[0] == "folder") { Parallel.ForEach(Directory.GetFiles(a[1]), f => Save(f, Path.Combine(a[2], Path.GetFileName(f)), int.Parse(a[3]), 0)); return 0; }
        bool folder = Directory.Exists(a[3]);
        double ms = 0;
        int w = 0, h = 0, n = 0, row = 0;
        byte[] pixels = null;
        foreach (var file in folder ? Directory.GetFiles(a[3]) : new[] { a[3], a[3] }) {
            var t = Stopwatch.StartNew();
            var s = Open(file, a[1] == "screen" ? 1920 : 0);
            // (Asked for a HEIC's own four bytes a pixel, the codec takes 1700 ms for 24 megapixels; for three, 330.)
            if (s.Format != PixelFormats.Bgr24) s = new FormatConvertedBitmap(s, PixelFormats.Bgr24, null, 0);
            w = s.PixelWidth; h = s.PixelHeight; n = s.Format.BitsPerPixel / 8;
            row = (w * n + 3) / 4 * 4;
            pixels = new byte[row * h];
            s.CopyPixels(pixels, row, 0);
            ms = t.Elapsed.TotalMilliseconds + (folder ? ms : 0);
        }
        if (a[2] != "-") using (var f = File.Create(a[2])) for (int y = 8; y < h; y += 16) for (int x = 8; x < w; x += 16) f.Write(pixels, y * row + x * n, 3);
        Console.WriteLine(string.Format(CultureInfo.InvariantCulture, "{{\"ms\":{0},\"size\":[{1},{2}],\"arch\":\"{3}\"}}", ms, w, h, Environment.GetEnvironmentVariable("PROCESSOR_ARCHITECTURE")));
        return 0;
    }
}
