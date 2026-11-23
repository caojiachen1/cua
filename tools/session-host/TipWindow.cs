using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Runtime.InteropServices;

namespace CuaSessionHost
{
    /// <summary>
    /// 头顶提示（设计 tipWindow / 浏览器 shield .pill 式）：alpha≈1 分层子窗口不可见
    /// 但占据 z-order 合成层——普通 Label 会被同父的 layered 窗口永远盖住
    /// （DWM 对 layered 兄弟恒定置顶），所以提示自己也必须是 layered 窗口。
    /// 视觉：胶囊形（黑 .88 底、白 .30 描边）、白点闪烁（1.2s）、白粗体文字。
    /// 每帧 UpdateLayeredWindow（逐像素 alpha，胶囊外透明）。
    /// </summary>
    internal sealed class TipWindow : IDisposable
    {
        private const int WsChild = 0x40000000;
        private const int WsExLayered = 0x00080000;
        private const int WsExTransparent = 0x00000020;
        private const int WsExNoActivate = 0x08000000;
        private const uint UlwAlpha = 0x00000002;

        private static string _className;
        private static WndProcDelegate _wndProc;
        private static TipWindow _active;
        private static readonly object Gate = new object();

        private IntPtr _hwnd;
        private Bitmap _bmp;
        private Graphics _gfx;
        private string _text = "";
        private bool _blinkOn = true;
        private bool _alert;

        public bool IsAlive
        {
            get { return _hwnd != IntPtr.Zero && IsWindow(_hwnd); }
        }

        public TipWindow(IntPtr parent)
        {
            EnsureClass();
            _hwnd = CreateWindowExW(
                WsExLayered | WsExTransparent | WsExNoActivate, _className, "", WsChild,
                0, 0, 1, 1, parent, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero);
            if (_hwnd == IntPtr.Zero)
                throw new InvalidOperationException("tip window could not be created");
            // ULW 只合成像素、不显示隐藏窗口——必须显式 SW_SHOW，
            // 否则提示永远不出现在屏幕上（与 pointer.rs 宿主同一坑）
            ShowWindow(_hwnd, 5 /* SW_SHOW */);
            // 提示要压在 RDP 画面和遮罩之上：两者可能在本窗口之后重建。
            SetWindowPos(_hwnd, IntPtr.Zero /* HWND_TOP */, 0, 0, 0, 0,
                0x0001 | 0x0002 | 0x0004 /* NOSIZE | NOMOVE | NOACTIVATE */);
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
        /// 渲染提示胶囊到 video（内容区坐标）顶端居中。blinkOn 控制白点闪烁，
        /// alert=true 时圆点为琥珀色且常亮（被打断/接管状态）。text 为空 = 隐藏。
        /// </summary>
        public void Render(IntPtr contentHandle, Rectangle video, string text,
            bool blinkOn, bool alert, float uiScale)
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            _text = text ?? "";
            _blinkOn = blinkOn;
            _alert = alert;
            int w = Math.Max(1, video.Width);
            int h = Math.Max(1, video.Height);
            EnsureSurface(w, h);
            _gfx.Clear(Color.Transparent);
            if (!string.IsNullOrEmpty(_text))
            {
                DrawPill(g: _gfx, w: w, h: h, uiScale: uiScale);
            }
            // 子窗口 ULW 用父客户区坐标；video 已是内容区坐标
            Ulw(video.Location, w, h);        }

        public void Hide()
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            ShowWindow(_hwnd, 0 /* SW_HIDE */);
        }

        private void DrawPill(Graphics g, int w, int h, float uiScale)
        {
            using (var font = Theme.Ui(9.5f, FontStyle.Bold))
            using (var fmt = new StringFormat(StringFormat.GenericTypographic))
            {
                fmt.Alignment = StringAlignment.Near;
                fmt.LineAlignment = StringAlignment.Center;
                fmt.FormatFlags |= StringFormatFlags.NoWrap | StringFormatFlags.NoClip;

                var textSize = g.MeasureString(_text, font, new PointF(0, 0), fmt);
                float dotR = 3f * uiScale;
                float padX = 8f * uiScale;
                float gap = 8f * uiScale;
                float textW = textSize.Width + 1f;
                float pillH = Math.Max((int)Math.Round(26 * uiScale), (int)Math.Ceiling(textSize.Height));
                float pillW = padX + dotR * 2 + gap + textW + padX;
                float pillX = Math.Max(2, (w - pillW) / 2f);
                float pillY = Math.Max(2, (int)Math.Round(8 * uiScale));

                var pillRect = new RectangleF(pillX, pillY, pillW, pillH);
                using (var path = RoundedPath(pillRect, pillH / 2f))
                using (var bg = new SolidBrush(Color.FromArgb(224, 0, 0, 0)))
                using (var border = new Pen(Color.FromArgb(77, 255, 255, 255), 1f))
                {
                    g.FillPath(bg, path);
                    g.DrawPath(border, path);
                }

                // 白点：接管/被打断 = 琥珀色常亮；控制中 = 白色闪烁
                var dotColor = _alert
                    ? Color.FromArgb(255, 251, 191, 36)
                    : Color.FromArgb(_blinkOn ? 255 : 64, 255, 255, 255);
                using (var dot = new SolidBrush(dotColor))
                {
                    float dotCx = pillX + padX + dotR;
                    float dotCy = pillY + pillH / 2f;
                    g.FillEllipse(dot, dotCx - dotR, dotCy - dotR, dotR * 2, dotR * 2);
                }

                using (var brush = new SolidBrush(Color.White))
                {
                    // Center the text line and the dot on the same pill midline.
                    var textRect = new RectangleF(
                        pillX + padX + dotR * 2 + gap,
                        pillY,
                        textW,
                        pillH);
                    g.DrawString(_text, font, brush, textRect, fmt);
                }
            }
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
            FreeBitmap();
            _bmp = new Bitmap(w, h, System.Drawing.Imaging.PixelFormat.Format32bppArgb);
            _gfx = Graphics.FromImage(_bmp);
            _gfx.SmoothingMode = SmoothingMode.AntiAlias;
        }

        private static GraphicsPath RoundedPath(RectangleF rc, float radius)
        {
            var path = new GraphicsPath();
            float d = radius * 2;
            // A full-height pill has rc.Height == d; that must still take the
            // arc path, otherwise the left/right ends collapse to a square.
            if (d <= 0 || rc.Width < d || rc.Height < d)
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
                CopyPremultiplied(dibBits, _bmp, w, h);
                UpdateLayeredWindow(_hwnd, screenDc, ref dst, ref size,
                    memDc, ref zero, 0, ref blend, UlwAlpha);
            }
            finally
            {
                if (old != IntPtr.Zero) SelectObject(memDc, old);
                // 每帧必须删掉 DIB，否则 30fps 两分钟就把进程的 GDI 句柄打满，
                // 之后 UpdateLayeredWindow 静默失败——提示从此不再刷新。
                if (dib != IntPtr.Zero) DeleteObject(dib);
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

        private struct BLENDFUNCTION
        {
            public byte BlendOp;
            public byte BlendFlags;
            public byte SourceConstantAlpha;
            public byte AlphaFormat;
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

        [DllImport("gdi32.dll")]
        private static extern IntPtr CreateDIBSection(IntPtr dc, ref BitmapInfo info,
            uint usage, out IntPtr bits, IntPtr section, uint offset);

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
        private static extern IntPtr SelectObject(IntPtr dc, IntPtr obj);

        [DllImport("gdi32.dll")]
        private static extern bool DeleteDC(IntPtr dc);

        [DllImport("gdi32.dll")]
        private static extern bool DeleteObject(IntPtr obj);

        [DllImport("user32.dll")]
        private static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int cx, int cy, uint flags);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
        private static extern IntPtr GetModuleHandleW(string name);

        private static void EnsureClass()
        {
            lock (Gate)
            {
                if (_className != null) return;
                _className = "CuaTipWindow";
                _wndProc = TipWndProcThunk;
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
                    throw new InvalidOperationException("tip window class could not be registered");
            }
        }

        private static IntPtr TipWndProcThunk(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam)
        {
            // ULW 窗口从不走 WM_PAINT：每帧的像素由 UpdateLayeredWindow 提供
            return DefWindowProcW(hwnd, msg, wParam, lParam);
        }
    }
}
