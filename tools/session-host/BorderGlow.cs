using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Runtime.InteropServices;

namespace CuaSessionHost
{
    /// <summary>
    /// 控制遮罩：对齐浏览器 shield 的"彩色渐变呼吸边框"
    /// （browser/extension/content/shield.js 的 .frame 视觉）：
    ///  - 白色 1px 硬边 rim（alpha .98）
    ///  - 白雾从边缘向内 10px 渐隐（峰值 .55）
    ///  - 彩色洗色从边缘向内 30px 渐隐（峰值 .92）
    ///    青(125,211,252) → 紫(167,139,250) → 粉(244,114,182) → 金(251,191,36)
    ///  - 呼吸 2.8s ease-in-out：0/100% 暗（透明度 .38 / 亮度 .85），
    ///    50% 最亮（1 / 1.25）；一个周期内完整亮→暗往返，循环无接缝
    ///  - 圆角 18px；WS_EX_TRANSPARENT 点击穿透；每帧 UpdateLayeredWindow
    ///    （逐像素 alpha，alpha=0 的区域自动点击穿透）
    ///
    /// 渐变改为按像素计算圆角矩形的有符号距离场（余弦 falloff），
    /// 替代原先"一圈圈描边"的近似，避免 step 步进造成的色块与锯齿。
    /// 辉光深度随窗口宽度缩放（1600px 以下按比例收窄，最低 35%）。
    /// </summary>
    internal sealed class BorderGlow : IDisposable
    {
        private const int WsChild = 0x40000000;
        private const int WsExLayered = 0x00080000;
        private const int WsExTransparent = 0x00000020;
        private const int WsExNoActivate = 0x08000000;
        private const uint UlwAlpha = 0x00000002;

        // 相对原 CSS（rim 2 / haze 30 / tint 90）整体收到约 1/3，并保持 1px 硬边。
        private const double RimCssPx = 1.0;
        private const double HazeCssPx = 10.0;
        private const double TintCssPx = 30.0;
        // 窗口宽度基准值：低于它时辉光按比例变细，高于它保持全厚度。
        private const double GlowRefWidthPx = 1600.0;
        private const double GlowMinScale = 0.35;

        private static string _className;
        private static WndProcDelegate _wndProc;
        private static BorderGlow _active;
        private static readonly object Gate = new object();

        private IntPtr _hwnd;
        private Size _size;
        private Bitmap _bmp;
        private Graphics _gfx;

        // 逐像素 falloff 查表：按尺寸/圆角/深度预计算一次，每帧只做合成。
        private int _maskW, _maskH, _maskRadius, _maskRim, _maskHaze, _maskTint;
        private byte[] _tintF, _hazeF, _rimF;

        public bool IsAlive
        {
            get { return _hwnd != IntPtr.Zero && IsWindow(_hwnd); }
        }

        public BorderGlow(IntPtr parent)
        {
            EnsureClass();
            _hwnd = CreateWindowExW(
                WsExLayered | WsExTransparent | WsExNoActivate, _className, "", WsChild,
                0, 0, 1, 1, parent, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero);
            if (_hwnd == IntPtr.Zero)
                throw new InvalidOperationException("control mask window could not be created");
            lock (Gate) { _active = this; }
        }

        public void Dispose()
        {
            var hwnd = _hwnd;
            _hwnd = IntPtr.Zero;
            lock (Gate) { if (_active != null && !IsWindow(_hwnd)) _active = null; }
            if (hwnd != IntPtr.Zero && IsWindow(hwnd)) DestroyWindow(hwnd);
            FreeBitmap();
        }

        /// <summary>
        /// 渲染一帧并 ULW 到 video（内容区坐标，宿主负责换算屏幕位置）。
        /// breatheT/tintT 都是 0..1 的归一化相位（宿主按 2.8s/9s 周期推进）。
        /// </summary>
        public void Render(IntPtr contentHandle, Rectangle video,
            double breatheT, double tintT, float uiScale)
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            int w = Math.Max(1, video.Width);
            int h = Math.Max(1, video.Height);
            EnsureSurface(w, h);

            double ease = EaseInOut(breatheT);
            double opacity = 0.38 + 0.62 * ease;               // CSS: .38 → 1
            double brightness = 0.85 + 0.40 * ease;            // CSS: .85 → 1.25
            Color tint = TintAt(tintT);

            int radius = Math.Max(2, (int)Math.Round(18 * uiScale));
            radius = Math.Min(radius, Math.Min(w, h) / 2);
            // 辉光厚度跟随窗口宽度收缩：1600 设备 px 以上保持全厚度，
            // 小窗按比例变细（下限 35%），避免 PiP 里一圈粗框糊住内容。
            double glowScale = Math.Max(GlowMinScale, Math.Min(1.0, w / GlowRefWidthPx));
            int rimPx = Math.Max(1, (int)Math.Round(RimCssPx * uiScale * glowScale));
            int hazeDepth = Math.Max(1, (int)Math.Round(HazeCssPx * uiScale * glowScale));
            int tintDepth = Math.Max(1, (int)Math.Round(TintCssPx * uiScale * glowScale));

            EnsureMask(w, h, radius, rimPx, hazeDepth, tintDepth);
            DrawFrame(tint, opacity, brightness, w, h);

            // 子窗口的 UpdateLayeredWindow 用父客户区坐标（video 本身就是内容区坐标）
            Ulw(video.Location, w, h);
        }

        public void Hide()
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            ShowWindow(_hwnd, 0 /* SW_HIDE */);
        }

        public void Show()
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            ShowWindow(_hwnd, 5 /* SW_SHOW */);
        }

        private void FreeBitmap()
        {
            _gfx?.Dispose();
            _gfx = null;
            _bmp?.Dispose();
            _bmp = null;
        }

        private void EnsureSurface(int w, int h)
        {
            if (_bmp != null && _bmp.Width == w && _bmp.Height == h) return;
            _bmp?.Dispose();
            _gfx?.Dispose();
            _bmp = new Bitmap(w, h, System.Drawing.Imaging.PixelFormat.Format32bppArgb);
            _gfx = Graphics.FromImage(_bmp);
            _gfx.SmoothingMode = SmoothingMode.AntiAlias;
            // 只清一次：每帧只重写有辉光的边缘像素，内部保持全透明可点击穿透。
            _gfx.Clear(Color.Transparent);
            _maskW = 0;
            _maskH = 0;
        }

        private static double EaseInOut(double t)
        {
            // 对应 CSS keyframes：0% / 100% 为暗值，50% 为最亮。
            // 一个 2.8s 周期内必须完整地"亮→暗"往返，用 2π 余弦；
            // 若只走半周期，相位归零时就会从最亮直接跳回最暗（sawtooth）。
            return 0.5 - 0.5 * Math.Cos(2.0 * Math.PI * Math.Max(0.0, Math.Min(1.0, t)));
        }

        private static Color TintAt(double t)
        {
            // cua-tint-cycle 9s linear：四色循环 + 相邻插值
            Color[] stops =
            {
                Color.FromArgb(232, 125, 211, 252),   // sky
                Color.FromArgb(232, 167, 139, 250),   // violet
                Color.FromArgb(232, 244, 114, 182),   // pink
                Color.FromArgb(232, 251, 191, 36),    // amber
            };
            double p = (t % 1.0) * stops.Length;
            int i = (int)p;
            double f = p - i;
            Color a = stops[i % stops.Length];
            Color b = stops[(i + 1) % stops.Length];
            return Color.FromArgb(
                a.A,
                Clamp(a.R + (b.R - a.R) * f),
                Clamp(a.G + (b.G - a.G) * f),
                Clamp(a.B + (b.B - a.B) * f));
        }

        private static int Clamp(double v)
        {
            return (int)Math.Max(0, Math.Min(255, Math.Round(v)));
        }

        /// <summary>
        /// 预计算每像素的 falloff 系数：圆角矩形有符号距离场，
        /// 彩色 / 白雾用余弦曲线平滑衰减，rim 单独在边缘 1px 内。
        /// </summary>
        private void EnsureMask(int w, int h, int radius, int rimPx, int hazeDepth, int tintDepth)
        {
            if (_maskW == w && _maskH == h && _maskRadius == radius &&
                _maskRim == rimPx && _maskHaze == hazeDepth && _maskTint == tintDepth)
                return;

            _maskW = w; _maskH = h; _maskRadius = radius;
            _maskRim = rimPx; _maskHaze = hazeDepth; _maskTint = tintDepth;

            int n = w * h;
            if (_tintF == null || _tintF.Length != n)
            {
                _tintF = new byte[n];
                _hazeF = new byte[n];
                _rimF = new byte[n];
            }

            // 尺寸/深度变化后旧带区可能残留，重画前先清空。
            _gfx.Clear(Color.Transparent);

            double hw = w / 2.0, hh = h / 2.0, rad = radius;
            for (int y = 0; y < h; y++)
            {
                double py = y + 0.5 - hh;
                int row = y * w;
                for (int x = 0; x < w; x++)
                {
                    double px = x + 0.5 - hw;
                    double qx = Math.Abs(px) - (hw - rad);
                    double qy = Math.Abs(py) - (hh - rad);
                    double ox = Math.Max(qx, 0.0), oy = Math.Max(qy, 0.0);
                    double sdf = Math.Sqrt(ox * ox + oy * oy) +
                                 Math.Min(Math.Max(qx, qy), 0.0) - rad;
                    double inward = -sdf;
                    // 边缘 1px 抗锯齿覆盖；圆角外的像素完全透明。
                    double cov = Clamp01(0.5 - sdf);
                    _tintF[row + x] = (byte)Math.Round(255.0 * cov * Falloff(inward, tintDepth));
                    _hazeF[row + x] = (byte)Math.Round(255.0 * cov * Falloff(inward, hazeDepth));
                    _rimF[row + x] = (byte)Math.Round(255.0 * cov * RimProfile(inward, rimPx));
                }
            }
        }

        private static double Clamp01(double v)
        {
            return v <= 0 ? 0 : (v >= 1 ? 1 : v);
        }

        /// <summary>余弦 falloff：边缘为 1，到 depth 处平滑归零（两端导数为 0）。</summary>
        private static double Falloff(double inward, int depth)
        {
            if (inward <= 0) return 1.0;
            double t = inward / depth;
            if (t >= 1) return 0.0;
            return 0.5 * (1.0 + Math.Cos(Math.PI * t));
        }

        /// <summary>1px 白边：在 rim + 0.5 处完全消失，带 1px 软化。</summary>
        private static double RimProfile(double inward, int rimPx)
        {
            return Clamp01(rimPx + 0.5 - inward);
        }

        /// <summary>
        /// 逐像素合成 tint → haze → rim（预乘 alpha 直接写入位图，ULW 直接搬运）。
        /// 只有带内像素参与计算，内部透明区域每帧跳过。
        /// </summary>
        private unsafe void DrawFrame(Color tint, double opacity, double brightness, int w, int h)
        {
            var data = _bmp.LockBits(new Rectangle(0, 0, w, h),
                System.Drawing.Imaging.ImageLockMode.WriteOnly,
                System.Drawing.Imaging.PixelFormat.Format32bppArgb);
            try
            {
                float kt = (float)(0.92 * opacity);
                float kh = (float)(0.55 * opacity);
                float kr = (float)(0.98 * opacity);
                float tr = (float)Clamp(tint.R * brightness);
                float tg = (float)Clamp(tint.G * brightness);
                float tb = (float)Clamp(tint.B * brightness);

                byte* basePtr = (byte*)data.Scan0;
                int stride = data.Stride;
                for (int y = 0; y < h; y++)
                {
                    byte* p = basePtr + y * stride;
                    int row = y * w;
                    for (int x = 0; x < w; x++, p += 4)
                    {
                        byte tf = _tintF[row + x];
                        byte hf = _hazeF[row + x];
                        byte rf = _rimF[row + x];
                        if ((tf | hf | rf) == 0) continue;

                        float at = tf * kt / 255f;
                        float ah = hf * kh / 255f;
                        float ar = rf * kr / 255f;

                        // 预乘颜色：先 tint，再白雾，最后白 rim。
                        float pr = tr * at, pg = tg * at, pb = tb * at;
                        float pa = at;

                        pr = 255f * ah + pr * (1f - ah);
                        pg = 255f * ah + pg * (1f - ah);
                        pb = 255f * ah + pb * (1f - ah);
                        pa = ah + pa * (1f - ah);

                        pr = 255f * ar + pr * (1f - ar);
                        pg = 255f * ar + pg * (1f - ar);
                        pb = 255f * ar + pb * (1f - ar);
                        pa = ar + pa * (1f - ar);

                        p[0] = (byte)pb;
                        p[1] = (byte)pg;
                        p[2] = (byte)pr;
                        p[3] = (byte)(pa * 255f);
                    }
                }
            }
            finally
            {
                _bmp.UnlockBits(data);
            }
        }

        // ------------------------------------------------------------- ULW

        /// <summary>
        /// 合成一帧。dstPt 是父客户区坐标（子窗口的 ULW 语义），不是屏幕坐标。
        /// </summary>
        private void Ulw(Point dstPt, int w, int h)
        {
            if (_bmp == null) return;
            var dst = new POINT { x = dstPt.X, y = dstPt.Y };
            var size = new SIZE { cx = w, cy = h };
            var zero = new POINT { x = 0, y = 0 };
            var blend = new BLENDFUNCTION
            {
                BlendOp = 0,               // AC_SRC_OVER
                SourceConstantAlpha = 255, // 逐像素 alpha 已在位图里
                AlphaFormat = 1,           // AC_SRC_ALPHA
            };

            var screenDc = GetDC(IntPtr.Zero);
            var memDc = CreateCompatibleDC(screenDc);
            IntPtr old = IntPtr.Zero;
            IntPtr dib = IntPtr.Zero;
            try
            {
                var info = new BitmapInfo
                {
                    Header = new BitmapInfoHeader
                    {
                        Size = (uint)Marshal.SizeOf(typeof(BitmapInfoHeader)),
                        Width = w,
                        Height = -h,           // top-down
                        Planes = 1,
                        BitCount = 32,
                        Compression = 0,       // BI_RGB
                    }
                };
                IntPtr dibBits;
                dib = CreateDIBSection(memDc, ref info, 0, out dibBits, IntPtr.Zero, 0);
                if (dib == IntPtr.Zero || dibBits == IntPtr.Zero) return;
                old = SelectObject(memDc, dib);
                CopyBitmap(dibBits, _bmp, w, h);
                UpdateLayeredWindow(_hwnd, screenDc, ref dst, ref size,
                    memDc, ref zero, 0, ref blend, UlwAlpha);
            }
            finally
            {
                if (old != IntPtr.Zero) SelectObject(memDc, old);
                // CreateDIBSection 返回的位图必须显式删除：DeleteDC 不会回收它。
                // 每帧泄漏一个 GDI 对象会在几分钟内打满 10000 句柄配额，之后
                // UpdateLayeredWindow 静默失败——遮罩冻结、提示再也不出现。
                if (dib != IntPtr.Zero) DeleteObject(dib);
                DeleteDC(memDc);
                ReleaseDC(IntPtr.Zero, screenDc);
            }
        }

        /// <summary>位图里已经是预乘 alpha，直接按行拷进 DIB（顶部向下）。</summary>
        private unsafe void CopyBitmap(IntPtr dibBits, Bitmap bmp, int w, int h)
        {
            var rect = new Rectangle(0, 0, w, h);
            var data = bmp.LockBits(rect, System.Drawing.Imaging.ImageLockMode.ReadOnly,
                System.Drawing.Imaging.PixelFormat.Format32bppArgb);
            try
            {
                byte* src = (byte*)data.Scan0;
                byte* dst = (byte*)dibBits;
                int rowBytes = w * 4;
                for (int y = 0; y < h; y++)
                {
                    Buffer.MemoryCopy(src + y * data.Stride, dst + y * rowBytes,
                        rowBytes, rowBytes);
                }
            }
            finally
            {
                bmp.UnlockBits(data);
            }
        }

        private struct BitmapInfoHeader
        {
            public uint Size;
            public int Width;
            public int Height;
            public ushort Planes;
            public ushort BitCount;
            public uint Compression;
            public uint SizeImage;
            public int XPelsPerMeter;
            public int YPelsPerMeter;
            public uint ColorsUsed;
            public uint ColorsImportant;
        }

        private struct BitmapInfo
        {
            public BitmapInfoHeader Header;
        }

        private struct BLENDFUNCTION
        {
            public byte BlendOp;
            public byte BlendFlags;
            public byte SourceConstantAlpha;
            public byte AlphaFormat;
        }

        private struct POINT
        {
            public int x;
            public int y;
        }

        private struct SIZE
        {
            public int cx;
            public int cy;
        }

        // ------------------------------------------------------------- class

        private delegate IntPtr WndProcDelegate(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam);

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        private struct WndClassEx
        {
            public uint Size;
            public uint Style;
            public WndProcDelegate WndProc;
            public int ClsExtra;
            public int WndExtra;
            public IntPtr Instance;
            public IntPtr Icon;
            public IntPtr Cursor;
            public IntPtr Background;
            public string MenuName;
            public string ClassName;
            public IntPtr IconSmall;
        }

        [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        private static extern IntPtr CreateWindowExW(int exStyle, string className, string windowName,
            int style, int x, int y, int width, int height, IntPtr parent, IntPtr menu, IntPtr instance, IntPtr param);

        [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        private static extern ushort RegisterClassExW(ref WndClassEx wc);

        [DllImport("user32.dll")]
        private static extern IntPtr DefWindowProcW(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam);

        [DllImport("user32.dll")]
        private static extern bool ShowWindow(IntPtr hwnd, int cmd);

        [DllImport("user32.dll")]
        private static extern bool IsWindow(IntPtr hwnd);

        [DllImport("user32.dll")]
        private static extern bool DestroyWindow(IntPtr hwnd);

        [DllImport("user32.dll")]
        private static extern bool UpdateLayeredWindow(IntPtr hwnd, IntPtr dstDc, ref POINT dst, ref SIZE size,
            IntPtr srcDc, ref POINT src, uint colorKey, ref BLENDFUNCTION blend, uint flags);

        [DllImport("user32.dll")]
        private static extern IntPtr GetDC(IntPtr hwnd);

        [DllImport("user32.dll")]
        private static extern int ReleaseDC(IntPtr hwnd, IntPtr dc);

        [DllImport("gdi32.dll")]
        private static extern IntPtr CreateCompatibleDC(IntPtr dc);

        [DllImport("gdi32.dll")]
        private static extern IntPtr CreateDIBSection(IntPtr dc, ref BitmapInfo info,
            uint usage, out IntPtr bits, IntPtr section, uint offset);

        [DllImport("gdi32.dll")]
        private static extern IntPtr SelectObject(IntPtr dc, IntPtr obj);

        [DllImport("gdi32.dll")]
        private static extern bool DeleteDC(IntPtr dc);

        [DllImport("gdi32.dll")]
        private static extern bool DeleteObject(IntPtr obj);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
        private static extern IntPtr GetModuleHandleW(string name);

        private static void EnsureClass()
        {
            lock (Gate)
            {
                if (_className != null) return;
                _className = "CuaControlMaskWindow";
                _wndProc = MaskWndProcThunk;
                var wc = new WndClassEx
                {
                    Size = (uint)Marshal.SizeOf(typeof(WndClassEx)),
                    Style = 0,
                    WndProc = _wndProc,
                    Instance = GetModuleHandleW(null),
                    Cursor = IntPtr.Zero,
                    Background = IntPtr.Zero,
                    ClassName = _className,
                };
                if (RegisterClassExW(ref wc) == 0)
                    throw new InvalidOperationException("control mask window class could not be registered");
            }
        }

        private static IntPtr MaskWndProcThunk(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam)
        {
            // ULW 窗口从不走 WM_PAINT：每帧的像素由 UpdateLayeredWindow 提供
            return DefWindowProcW(hwnd, msg, wParam, lParam);
        }
    }
}
