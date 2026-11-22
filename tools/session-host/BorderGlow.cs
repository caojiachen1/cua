using System;
using System.Drawing;
using System.Runtime.InteropServices;

namespace CuaSessionHost
{
    /// <summary>
    /// 控制遮罩：点击穿透的分层子窗口，沿视频区四边画一圈脉动辉光。
    /// agent screenBorder 语义（反汇编参数）：边框 12px、透明度
    /// 0.35↔0.65、900ms 脉动周期；颜色键背景 + LWA_COLORKEY 让边框以外完全
    /// 透明，LWA_ALPHA 负责脉动。WS_EX_TRANSPARENT 让边框不拦截鼠标。
    /// </summary>
    internal sealed class BorderGlow : IDisposable
    {
        private const int WmPaint = 0x000F;
        private const int WsChild = 0x40000000;
        private const int WsExLayered = 0x00080000;
        private const int WsExTransparent = 0x00000020;
        private const int SwHide = 0;
        private const int SwpNoSize = 0x0001;
        private const int SwpNoMove = 0x0002;
        private const int SwpNoActivate = 0x0010;
        private const int LwaColorKey = 0x0001;
        private const int LwaAlpha = 0x0002;
        // 背景颜色键：与 Theme.Accent 辉光色绝不相等的暗色
        private static readonly uint ColorKeyRef = 0x00020001;   // RGB(01,00,02)

        private static string _className;
        private static WndProcDelegate _wndProc;
        private static BorderGlow _active;
        private static readonly object Gate = new object();

        private IntPtr _hwnd;
        private int _thickness = 12;

        public bool IsAlive
        {
            get { return _hwnd != IntPtr.Zero && IsWindow(_hwnd); }
        }

        public BorderGlow(IntPtr parent)
        {
            EnsureClass();
            _hwnd = CreateWindowExW(
                WsExLayered | WsExTransparent, _className, "", WsChild,
                0, 0, 1, 1, parent, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero);
            if (_hwnd == IntPtr.Zero)
                throw new InvalidOperationException("border glow window could not be created");
            lock (Gate) { _active = this; }
        }

        public void Dispose()
        {
            var hwnd = _hwnd;
            _hwnd = IntPtr.Zero;
            lock (Gate) { if (_active != null && !IsWindow(_hwnd)) _active = null; }
            if (hwnd != IntPtr.Zero && IsWindow(hwnd)) DestroyWindow(hwnd);
        }

        public void Move(int x, int y, int width, int height, int thickness)
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            _thickness = Math.Max(2, thickness);
            MoveWindow(_hwnd, x, y, Math.Max(1, width), Math.Max(1, height), true);
        }

        public void Show()
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            ShowWindow(_hwnd, 5 /* SW_SHOW */);
        }

        public void Hide()
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            ShowWindow(_hwnd, SwHide);
        }

        /// <summary>alpha 0..1：agent 900ms 周期 0.35↔0.65 由宿主正弦驱动。</summary>
        public void SetAlpha(double alpha01)
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            var a = (byte)Math.Max(0, Math.Min(255, (int)Math.Round(alpha01 * 255)));
            SetLayeredWindowAttributes(_hwnd, ColorKeyRef, a, LwaColorKey | LwaAlpha);
        }

        private void PaintFrame()
        {
            var dc = GetDC(_hwnd);
            if (dc == IntPtr.Zero) return;
            try
            {
                var rc = new RECT();
                GetClientRect(_hwnd, ref rc);
                int w = rc.Right - rc.Left;
                int h = rc.Bottom - rc.Top;
                if (w <= 0 || h <= 0) return;
                // 颜色键底：整面填 key 色（与 ColorKeyRef 相同的像素才透明）
                var keyBrush = CreateSolidBrush(ColorKeyRef);
                var rcAll = new RECT { Left = 0, Top = 0, Right = w, Bottom = h };
                FillRect(dc, ref rcAll, keyBrush);
                DeleteObject(keyBrush);
                // 辉光四边（Theme.Accent = RGB(96,205,255) → COLORREF 0x00FFCD60）
                var accent = CreateSolidBrush(0x00FFCD60);
                var top = new RECT { Left = 0, Top = 0, Right = w, Bottom = _thickness };
                var bottom = new RECT { Left = 0, Top = h - _thickness, Right = w, Bottom = h };
                var left = new RECT { Left = 0, Top = 0, Right = _thickness, Bottom = h };
                var right = new RECT { Left = w - _thickness, Top = 0, Right = w, Bottom = h };
                FillRect(dc, ref top, accent);
                FillRect(dc, ref bottom, accent);
                FillRect(dc, ref left, accent);
                FillRect(dc, ref right, accent);
                DeleteObject(accent);
            }
            finally
            {
                ReleaseDC(_hwnd, dc);
            }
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
        private static extern bool MoveWindow(IntPtr hwnd, int x, int y, int width, int height, bool repaint);

        [DllImport("user32.dll")]
        private static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int cx, int cy, int flags);

        [DllImport("user32.dll")]
        private static extern bool IsWindow(IntPtr hwnd);

        [DllImport("user32.dll")]
        private static extern bool DestroyWindow(IntPtr hwnd);

        [DllImport("user32.dll")]
        private static extern bool SetLayeredWindowAttributes(IntPtr hwnd, uint colorKey, byte alpha, uint flags);

        [DllImport("user32.dll")]
        private static extern bool GetClientRect(IntPtr hwnd, ref RECT rc);

        [DllImport("user32.dll")]
        private static extern IntPtr GetDC(IntPtr hwnd);

        [DllImport("user32.dll")]
        private static extern int ReleaseDC(IntPtr hwnd, IntPtr dc);

        [DllImport("gdi32.dll")]
        private static extern IntPtr CreateSolidBrush(uint color);

        [DllImport("user32.dll")]
        private static extern bool FillRect(IntPtr dc, ref RECT rc, IntPtr brush);

        [DllImport("gdi32.dll")]
        private static extern bool DeleteObject(IntPtr obj);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
        private static extern IntPtr GetModuleHandleW(string name);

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

        [StructLayout(LayoutKind.Sequential)]
        private struct RECT
        {
            public int Left;
            public int Top;
            public int Right;
            public int Bottom;
        }

        private static void EnsureClass()
        {
            lock (Gate)
            {
                if (_className != null) return;
                _className = "CuaBorderGlowWindow";
                _wndProc = BorderGlowWndProcThunk;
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
                    throw new InvalidOperationException("border glow window class could not be registered");
            }
        }

        private static IntPtr BorderGlowWndProcThunk(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam)
        {
            BorderGlow glow;
            lock (Gate) { glow = _active; }
            if (glow != null && msg == WmPaint)
            {
                glow.PaintFrame();
                return IntPtr.Zero;
            }
            return DefWindowProcW(hwnd, msg, wParam, lParam);
        }
    }
}
