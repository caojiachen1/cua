using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace CuaSessionHost
{
    /// <summary>
    /// 只读观察时的"输入屏蔽层"：一张 alpha≈1 的分层子窗口盖在 RDP 视频区上。
    /// 肉眼不可见，但接住全部鼠标消息——mstscax（画面窗口跑在它自己的线程上）
    /// 从此收不到任何真实输入，自然不再抢鼠标/抢焦点。拖动小窗、四角缩放、
    /// 双击最大化由屏蔽层的事件处理（替代 15ms 轮询猜测手势）。
    ///
    /// 这是agent（preview_host）验证过的做法：输入永远走程序化通道（inputSink /
    /// 会话内 SendInput），ActiveX 只是渲染表面。
    /// </summary>
    internal sealed class InputShield : IDisposable
    {
        private const int WmLButtonDown = 0x0201;
        private const int WmLButtonDblClk = 0x0203;
        private const int WmSetCursor = 0x0020;
        private const int WmLButtonUp = 0x0202;
        private const int WmMouseMove = 0x0200;
        private const int ClassDblClks = 0x0008;
        private const int WsChild = 0x40000000;
        private const int WsVisible = 0x10000000;
        private const int WsExLayered = 0x00080000;
        private const int SwHide = 0;
        private const int SwShow = 5;
        private const int SwpNoSize = 0x0001;
        private const int SwpNoMove = 0x0002;
        private const int SwpNoActivate = 0x0010;
        private const int LwaAlpha = 0x0002;
        private const byte ShieldAlpha = 1;   // 1/255：肉眼不可见，鼠标命中仍然有效

        private static string _className;
        private static WndProcDelegate _wndProc;
        private static InputShield _active;
        private static readonly object Gate = new object();

        private IntPtr _hwnd;

        public bool IsAlive
        {
            get { return _hwnd != IntPtr.Zero && IsWindow(_hwnd); }
        }

        /// <summary>窗口可见（子窗口由父窗体控制整体显隐）。</summary>
        public bool Visible
        {
            get { return IsAlive && IsWindowVisible(_hwnd); }
        }

        /// <summary>屏蔽层里的单击（拖动小窗/四角缩放的起点）。</summary>
        public Action Press;

        /// <summary>屏蔽层里的双击（最大化/还原）。</summary>
        public Action DoubleClick;

        public InputShield(IntPtr parent)
        {
            EnsureClass();
            _hwnd = CreateWindowExW(
                WsExLayered, _className, "", WsChild | WsVisible,
                0, 0, 1, 1, parent, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero);
            if (_hwnd == IntPtr.Zero)
                throw new InvalidOperationException("input shield window could not be created");
            // alpha=1 而非 WS_EX_TRANSPARENT：透传样式会让鼠标穿到 mstscax，
            // 正是我们不想要的；alpha=1 保持命中但肉眼不可见。
            SetLayeredWindowAttributes(_hwnd, 0, ShieldAlpha, LwaAlpha);
            lock (Gate) { _active = this; }
        }

        public void Dispose()
        {
            var hwnd = _hwnd;
            _hwnd = IntPtr.Zero;
            lock (Gate) { if (_active != null && !IsWindow(_hwnd)) _active = null; }
            if (hwnd != IntPtr.Zero && IsWindow(hwnd)) DestroyWindow(hwnd);
        }

        public void Move(int x, int y, int width, int height)
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            MoveWindow(_hwnd, x, y, Math.Max(1, width), Math.Max(1, height), false);
        }

        public void Show()
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            ShowWindow(_hwnd, SwShow);
        }

        public void Hide()
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            ShowWindow(_hwnd, SwHide);
        }

        /// <summary>插到指定画面控件之上（不置顶：AI 光标层必须保持在屏蔽层之上）。</summary>
        public void RaiseAbove(IntPtr sibling)
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd) || sibling == IntPtr.Zero || !IsWindow(sibling)) return;
            SetWindowPos(_hwnd, sibling, 0, 0, 0, 0, SwpNoMove | SwpNoSize | SwpNoActivate);
        }

        private IntPtr WndProc(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam)
        {
            switch (msg)
            {
                case WmLButtonDown:
                    Press?.Invoke();
                    return IntPtr.Zero;         // 吞掉，不让 mstscax/父链再看到
                case WmLButtonDblClk:
                    DoubleClick?.Invoke();
                    return IntPtr.Zero;
                case WmLButtonUp:
                case WmMouseMove:
                    return IntPtr.Zero;         // 拖动循环之外的位移不外泄
                case WmSetCursor:
                    return DefWindowProcW(hwnd, msg, wParam, lParam);
                default:
                    return DefWindowProcW(hwnd, msg, wParam, lParam);
            }
        }

        private static void EnsureClass()
        {
            lock (Gate)
            {
                if (_className != null) return;
                _className = "CuaInputShieldWindow";
                _wndProc = ShieldWndProcThunk;
                var wc = new WndClassEx
                {
                    Size = (uint)Marshal.SizeOf(typeof(WndClassEx)),
                    Style = ClassDblClks,
                    WndProc = _wndProc,
                    Instance = GetModuleHandleW(null),
                    Cursor = LoadCursorW(IntPtr.Zero, 32512 /* IDC_ARROW */),
                    ClassName = _className,
                };
                if (RegisterClassExW(ref wc) == 0)
                    throw new InvalidOperationException("input shield window class could not be registered");
            }
        }

        private static IntPtr ShieldWndProcThunk(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam)
        {
            InputShield shield;
            lock (Gate) { shield = _active; }
            if (shield != null)
            {
                var result = shield.WndProc(hwnd, msg, wParam, lParam);
                return result;
            }
            return DefWindowProcW(hwnd, msg, wParam, lParam);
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
        private static extern bool IsWindowVisible(IntPtr hwnd);

        [DllImport("user32.dll")]
        private static extern bool DestroyWindow(IntPtr hwnd);

        [DllImport("user32.dll")]
        private static extern bool SetLayeredWindowAttributes(IntPtr hwnd, uint colorKey, byte alpha, uint flags);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        private static extern IntPtr LoadCursorW(IntPtr instance, int cursorId);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
        private static extern IntPtr GetModuleHandleW(string name);
    }
}
