using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace CuaSessionHost
{
    /// <summary>
    /// 观察窗的输入路由层：铺满内容区的 alpha≈1 分层子窗口。真实鼠标永远先命中
    /// 这里，mstscax 的 Input Capture Window 只作为程序化转发的目标。
    ///
    /// 只读态：吞掉输入，把按下/双击解释成拖动/缩放/最大化手势；
    /// 接管态：按下、移动、滚轮、右键等按屏幕坐标映射后 PostMessage 给 RDP 的
    /// 输入窗口，键盘焦点仍留在输入窗口上——agent preview_host 的
    /// "UI 捕获输入 → inputSink/inputSink，ActiveX 只渲染" 同构。
    /// </summary>
    internal sealed class InputShield : IDisposable
    {
        private const int WmLButtonDown = 0x0201;
        private const int WmLButtonDblClk = 0x0203;
        private const int WmLButtonUp = 0x0202;
        private const int WmRButtonDown = 0x0204;
        private const int WmRButtonUp = 0x0205;
        private const int WmMButtonDown = 0x0207;
        private const int WmMButtonUp = 0x0208;
        private const int WmMouseMove = 0x0200;
        private const int WmMouseWheel = 0x020A;
        private const int WmMouseHWheel = 0x020E;
        private const int WmMouseActivate = 0x0021;
        private const int WmKeyDown = 0x0100;
        private const int WmKeyUp = 0x0101;
        private const int WmSysKeyDown = 0x0104;
        private const int WmSysKeyUp = 0x0105;
        private const int WmCaptureChanged = 0x0215;
        private const int WmSetCursor = 0x0020;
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
        private const int MaNoActivate = 3;
        private const byte ShieldAlpha = 1;   // 1/255：肉眼不可见，鼠标命中仍然有效

        private static string _className;
        private static WndProcDelegate _wndProc;
        private static InputShield _active;
        private static readonly object Gate = new object();

        private IntPtr _hwnd;
        private bool _forwarding;

        /// <summary>接管态：把真实鼠标消息映射后转发给 RDP 输入窗口。</summary>
        public bool RouteInput;

        /// <summary>RDP 的 Input Capture Window；为零时退回旧行为（隐藏屏蔽层）。</summary>
        public IntPtr InputTarget;

        /// <summary>按下时让 RDP 输入窗口拿回键盘焦点。</summary>
        public Action EnsureInputFocus;

        public bool IsAlive
        {
            get { return _hwnd != IntPtr.Zero && IsWindow(_hwnd); }
        }

        /// <summary>窗口可见（子窗口由父窗体控制整体显隐）。</summary>
        public bool Visible
        {
            get { return IsAlive && IsWindowVisible(_hwnd); }
        }

        /// <summary>只读态下的单击；返回 true 表示宿主已经接管为拖动/缩放。</summary>
        public Func<bool> Press;

        /// <summary>只读态下的双击；返回 true 表示宿主已经接管为最大化/还原。</summary>
        public Func<bool> DoubleClick;

        /// <summary>鼠标移动/进入时回调，宿主据此更新边缘缩放光标。</summary>
        public Action Hover;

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

        /// <summary>插到同级窗口最上层（必须压过 RDP 内部的 DirectX 输出子窗口）。</summary>
        public void RaiseAbove(IntPtr sibling)
        {
            if (_hwnd == IntPtr.Zero || !IsWindow(_hwnd)) return;
            // SetWindowPos 的 hWndInsertAfter 语义是"放到该窗口之后"（更低一层），
            // 之前传 sibling 反而把屏蔽层压到 RDP 下面，点击全被 OPWindowClass 吃掉。
            // HWND_TOP 才能保证屏蔽层浮到 _rdp 及其所有子窗口之上。
            SetWindowPos(_hwnd, IntPtr.Zero, 0, 0, 0, 0,
                SwpNoMove | SwpNoSize | SwpNoActivate);
        }

        private IntPtr WndProc(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam)
        {
            switch (msg)
            {
                case WmMouseActivate:
                    // 点击画面不应该把激活状态从宿主/RDP 输入窗口抢走
                    return (IntPtr)MaNoActivate;

                case WmLButtonDown:
                    if (Press != null && Press())
                        return IntPtr.Zero;     // 宿主接管为移动/缩放，系统循环自己捕获鼠标
                    BeginForward(msg, wParam, lParam);
                    return IntPtr.Zero;

                case WmRButtonDown:
                case WmMButtonDown:
                    BeginForward(msg, wParam, lParam);
                    return IntPtr.Zero;

                case WmLButtonDblClk:
                    if (DoubleClick != null && DoubleClick())
                        return IntPtr.Zero;     // 只读态：最大化/还原
                    BeginForward(msg, wParam, lParam);
                    return IntPtr.Zero;

                case WmLButtonUp:
                case WmRButtonUp:
                case WmMButtonUp:
                    if (_forwarding)
                    {
                        ForwardMouse(msg, wParam, lParam, false);
                        EndForward();
                    }
                    return IntPtr.Zero;         // 拖动循环之外的位移不外泄

                case WmMouseMove:
                    if (_forwarding)
                        ForwardMouse(msg, wParam, lParam, false);
                    else
                        Hover?.Invoke();
                    return IntPtr.Zero;

                case WmMouseWheel:
                case WmMouseHWheel:
                    if (RouteInput)
                        ForwardMouse(msg, wParam, lParam, true);  // wheel 的 lParam 是屏幕坐标
                    return IntPtr.Zero;

                case WmKeyDown:
                case WmKeyUp:
                case WmSysKeyDown:
                case WmSysKeyUp:
                    if (RouteInput)
                        ForwardKey(msg, wParam, lParam);
                    return IntPtr.Zero;

                case WmCaptureChanged:
                    _forwarding = false;
                    return IntPtr.Zero;

                case WmSetCursor:
                    Hover?.Invoke();
                    return (IntPtr)1;           // 光标由宿主按边缘/角落热区设置

                default:
                    return DefWindowProcW(hwnd, msg, wParam, lParam);
            }
        }

        private bool BeginForward(uint msg, IntPtr wParam, IntPtr lParam)
        {
            if (!RouteInput || InputTarget == IntPtr.Zero || !IsWindow(InputTarget))
                return false;
            try { EnsureInputFocus?.Invoke(); } catch { }
            SetCapture(_hwnd);
            _forwarding = true;
            ForwardMouse(msg, wParam, lParam, false);
            return true;
        }

        private void EndForward()
        {
            _forwarding = false;
            if (GetCapture() == _hwnd) ReleaseCapture();
        }

        private void ForwardMouse(uint msg, IntPtr wParam, IntPtr lParam, bool screenCoords)
        {
            if (InputTarget == IntPtr.Zero || !IsWindow(InputTarget)) return;
            long raw = lParam.ToInt64();
            int x = (short)(raw & 0xFFFF);
            int y = (short)((raw >> 16) & 0xFFFF);
            if (!screenCoords)
            {
                POINT pt;
                pt.x = x;
                pt.y = y;
                MapWindowPoints(_hwnd, InputTarget, ref pt, 1);
                x = pt.x;
                y = pt.y;
            }
            long packed = ((long)(y & 0xFFFF) << 16) | (long)(x & 0xFFFF);
            PostMessage(InputTarget, msg, wParam, (IntPtr)packed);
        }

        private void ForwardKey(uint msg, IntPtr wParam, IntPtr lParam)
        {
            if (InputTarget == IntPtr.Zero || !IsWindow(InputTarget)) return;
            PostMessage(InputTarget, msg, wParam, lParam);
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

        [StructLayout(LayoutKind.Sequential)]
        private struct POINT
        {
            public int x;
            public int y;
        }

        [DllImport("user32.dll")]
        private static extern IntPtr SetCapture(IntPtr hwnd);

        [DllImport("user32.dll")]
        private static extern bool ReleaseCapture();

        [DllImport("user32.dll")]
        private static extern IntPtr GetCapture();

        [DllImport("user32.dll")]
        private static extern int MapWindowPoints(IntPtr from, IntPtr to, ref POINT points, int count);

        [DllImport("user32.dll", SetLastError = true)]
        private static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr wParam, IntPtr lParam);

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
