using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Runtime.InteropServices;

namespace CuaSessionHost
{
    /// <summary>
    /// 控制遮罩：完全对齐浏览器 shield 的"彩色渐变呼吸边框"
    /// （browser/extension/content/shield.js 的 .frame 视觉）：
    ///  - 白色 2px 硬边 rim（alpha .98）
    ///  - 白雾从边缘向内 30px 渐隐（峰值 .55）
    ///  - 彩色洗色从边缘向内 90px 渐隐（峰值 .92），色相 9s 线性循环
    ///    青(125,211,252) → 紫(167,139,250) → 粉(244,114,182) → 金(251,191,36)
    ///  - 呼吸 2.8s ease-in-out：整体透明度 .38↔1、亮度 .85↔1.25
    ///  - 圆角 18px；WS_EX_TRANSPARENT 点击穿透；每帧 UpdateLayeredWindow
    ///    （逐像素 alpha，alpha=0 的区域自动点击穿透）
    /// </summary>
    internal sealed class BorderGlow : IDisposable
    {
        private const int WsChild = 0x40000000;
        private const int WsExLayered = 0x00080000;
        private const int WsExTransparent = 0x00000020;
        private const int WsExNoActivate = 0x08000000;
        private const uint UlwAlpha = 0x00000002;

        private static string _className;
        private static WndProcDelegate _wndProc;
        private static BorderGlow _active;
        private static readonly object Gate = new object();

        private IntPtr _hwnd;
        private Size _size;
        private Bitmap _bmp;
        private Graphics _gfx;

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

            _gfx.Clear(Color.Transparent);
            int radius = Math.Max(2, (int)Math.Round(18 * uiScale));

            // 从边缘向内的三层渐隐（CSS inset box-shadow 的近似：同心圆角描边，
            // 每层 alpha 随深度线性衰减；步长 6px 保证渐变连续）
            DrawFalloff(w, h, radius, 2, Color.White, 0.98f, opacity, brightness);
            DrawFalloff(w, h, radius, 30, Color.White, 0.55f, opacity, brightness);
            DrawFalloff(w, h, radius, 90, tint, 0.92f, opacity, brightness);

            Point screen = MapToScreen(contentHandle, video.Location);
            Ulw(screen, w, h);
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
        }

        private static double EaseInOut(double t)
        {
            // CSS ease-in-out 的近似：对称正弦缓动
            return 0.5 - 0.5 * Math.Cos(Math.PI * Math.Max(0.0, Math.Min(1.0, t)));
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
        /// 一层"从边缘向内 depth 像素渐隐"的彩色洗色：沿圆角矩形每 step 像素
        /// 描一圈，alpha 从 peak 线性衰减到 0（CSS inset box-shadow 的近似）。
        /// </summary>
        private void DrawFalloff(int w, int h, int radius, int depth,
            Color color, float peak, double opacity, double brightness)
        {
            int step = 6;
            for (int d = 0; d < depth; d += step)
            {
                float f = 1f - (float)d / depth;
                float alpha = (float)(peak * f * opacity * 255.0);
                if (alpha <= 1) continue;
                int inset = 1 + d / 2;
                var rc = new Rectangle(inset, inset,
                    Math.Max(1, w - inset * 2), Math.Max(1, h - inset * 2));
                int r = Math.Max(1, radius - d / 2);
                using (var path = RoundedPath(rc, r))
                using (var pen = new Pen(Brighten(color, alpha, brightness), step))
                {
                    _gfx.DrawPath(pen, path);
                }
            }
        }

        private static Color Brighten(Color color, float alpha, double brightness)
        {
            return Color.FromArgb(
                (int)Math.Round(alpha),
                Clamp(color.R * brightness),
                Clamp(color.G * brightness),
                Clamp(color.B * brightness));
        }

        private static GraphicsPath RoundedPath(Rectangle rc, int radius)
        {
            var path = new GraphicsPath();
            int d = radius * 2;
            if (d <= 0 || rc.Width <= d || rc.Height <= d)
            {
                path.AddRectangle(rc);
                return path;
            }
            path.AddArc(rc.X, rc.Y, d, d, 180, 90);
            path.AddArc(rc.Right - d, rc.Y, d, d, 270, 90);
            path.AddArc(rc.Right - d, rc.Bottom - d, d, d, 0, 90);
            path.AddArc(rc.X, rc.Bottom - d, d, d, 90, 90);
            path.CloseFigure();
            return path;
        }

        // ------------------------------------------------------------- ULW

        private Point MapToScreen(IntPtr contentHandle, Point videoLocation)
        {
            var pt = new POINT { x = videoLocation.X, y = videoLocation.Y };
            MapWindowPoints(contentHandle, IntPtr.Zero, ref pt, 1);
            return new Point(pt.x, pt.y);
        }

        private void Ulw(Point screen, int w, int h)
        {
            if (_bmp == null) return;
            var dst = new POINT { x = screen.X, y = screen.Y };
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
                var dib = CreateDIBSection(memDc, ref info, 0, out dibBits, IntPtr.Zero, 0);
                if (dib == IntPtr.Zero || dibBits == IntPtr.Zero) return;
                old = SelectObject(memDc, dib);
                CopyPremultiplied(dibBits, _bmp, w, h);
                UpdateLayeredWindow(_hwnd, screenDc, ref dst, ref size,
                    memDc, ref zero, 0, ref blend, UlwAlpha);
            }
            finally
            {
                if (old != IntPtr.Zero) SelectObject(memDc, old);
                DeleteDC(memDc);
                ReleaseDC(IntPtr.Zero, screenDc);
            }
        }

        private unsafe void CopyPremultiplied(IntPtr dibBits, Bitmap bmp, int w, int h)
        {
            var rect = new Rectangle(0, 0, w, h);
            var data = bmp.LockBits(rect, System.Drawing.Imaging.ImageLockMode.ReadOnly,
                System.Drawing.Imaging.PixelFormat.Format32bppArgb);
            try
            {
                byte* src = (byte*)data.Scan0;
                byte* dst = (byte*)dibBits;
                long count = (long)w * h;
                for (long i = 0; i < count; i++)
                {
                    // 源 BGRA（直线 alpha）→ 目标 premultiplied BGRA
                    byte b = src[0], gg = src[1], r = src[2], a = src[3];
                    dst[0] = (byte)(b * a / 255);
                    dst[1] = (byte)(gg * a / 255);
                    dst[2] = (byte)(r * a / 255);
                    dst[3] = a;
                    src += 4;
                    dst += 4;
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

        [DllImport("user32.dll")]
        private static extern int MapWindowPoints(IntPtr hWndFrom, IntPtr hWndTo, ref POINT pt, uint count);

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
