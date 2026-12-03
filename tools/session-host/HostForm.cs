using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace CuaSessionHost
{
    /// <summary>
    /// 观察窗宿主，按浮动预览窗的层级组织：
    ///   宿主 Form（原生 HWND / 无边框 chrome）
    ///     ├─ _bar：标题栏与按钮（WinForms 子控件）
    ///     └─ _content：视频宿主面板
    ///          ├─ SessionRdp：RDP ActiveX 子窗口，只做渲染
    ///          ├─ InputShield：覆盖内容区的输入路由层，真实鼠标先命中这里
    ///          └─ BorderGlow / TipWindow / CursorOverlay：同级分层子窗口
    /// 布局、拖动、缩放、边框和提示全部由宿主决定；RDP 子窗口只按
    /// MoveWindow 的矩形绘制，不参与窗口手势。
    /// </summary>
    internal sealed class HostForm : Form
    {
        private const int WsMinimizeBox = 0x00020000;

        // 画中画手势：在消息分发前截获，才能盖住 RDP ActiveX / RFB 子控件
        private const int WmMouseMove = 0x0200;
        private const int WmLButtonDown = 0x0201;
        private const int WmLButtonUp = 0x0202;
        private const int WmLButtonDblClk = 0x0203;
        private const int WmNcLButtonDblClk = 0x00A3;
        private const int WmSizing = 0x0214;
        private const int HtTopLeft = 13;
        private const int HtTopRight = 14;
        private const int HtBottomLeft = 16;
        private const int HtBottomRight = 17;
        private const int HtLeft = 10;
        private const int HtRight = 11;
        private const int HtTop = 12;
        private const int HtBottom = 15;
        private const int WmSetCursor = 0x0020;
        private const int HtCaption = 2;
        private const int WmEnterSizeMove = 0x0231;
        private const int WmExitSizeMove = 0x0232;
        private const int WmMouseActivate = 0x0021;
        private const int MaNoActivate = 3;

        [Flags]
        private enum PipZone
        {
            None = 0,
            Left = 1,
            Right = 2,
            Top = 4,
            Bottom = 8
        }

        /// <summary>
        /// 角落热区落在 _bar/_content 上，只有这两个窗口自己的 WM_SETCURSOR 能稳定
        /// 改光标（Form 的 WndProc 收不到）。所以直接子类化它们——用 AssignHandle
        /// 挂 NativeWindow 会在控件重建句柄后失效。**不**碰 RDP 控件：那里的光标
        /// 是 mstscax 画的远端光标，抢过来只会被它顶回去、闪一下。
        /// </summary>
        private sealed class PipSurface : Panel
        {
            internal HostForm Owner;

            internal PipSurface()
            {
                // 标题栏/画面是自己的 Paint 里整块填色：不双缓冲 + 不裁剪子窗口，
                // 填色会压到子按钮上，再等按钮自己重画——看着就是"半个按钮被盖住"。
                SetStyle(ControlStyles.AllPaintingInWmPaint |
                         ControlStyles.OptimizedDoubleBuffer |
                         ControlStyles.ResizeRedraw, true);
                DoubleBuffered = true;
            }

            protected override CreateParams CreateParams
            {
                get
                {
                    CreateParams cp = base.CreateParams;
                    cp.Style |= 0x02000000;   // WS_CLIPCHILDREN
                    return cp;
                }
            }

            protected override void WndProc(ref Message m)
            {
                // 标题栏/黑边不在 InputShield 覆盖范围内（shield 只盖内容区），
                // 四边/四角在 bar 上的那一段必须由 host surface 自己接住，
                // 否则只有内容区三边能缩放，顶边和上角是死的。
                if (m.Msg == 0x0201 /* WM_LBUTTONDOWN */ && Owner != null &&
                    Owner.TryBeginFrameGesture(Cursor.Position))
                {
                    m.Result = IntPtr.Zero;
                    return;
                }
                if (m.Msg == WmSetCursor && Owner != null && Owner.RelayCursor())
                {
                    m.Result = (IntPtr)1;
                    return;
                }
                base.WndProc(ref m);
            }
        }


        private readonly Options _opt;
        private readonly PipSurface _bar;
        private readonly PipSurface _content;
        private readonly SessionRdp _rdp;
        private readonly Label _title;
        private readonly Label _meta;
        private readonly StatusPill _statusPill;
        private readonly FluentButton _mode;
        private readonly FluentButton _takeover;
        private readonly FluentButton _release;
        private readonly FluentButton _settings;
        private readonly FluentButton _edge;
        private readonly FluentButton _minimize;
        private readonly FluentButton _maximize;
        private readonly FluentButton _close;
        private readonly System.Windows.Forms.Timer _poll;
        private readonly DateTime _started = DateTime.UtcNow;
        private readonly System.Windows.Forms.Timer _pipWatch;
        private bool _watchDown;

        private NotifyIcon _tray;
        private ContextMenuStrip _trayMenu;
        private ToolStripMenuItem _menuTakeover;
        private ToolStripMenuItem _menuRelease;
        private ToolStripMenuItem _menuStart;
        private ToolStripMenuItem _menuRestart;
        private ToolStripMenuItem _menuLogoff;
        private ToolStripMenuItem _menuExit;
        private ToolTip _tips;

        private HostPipe _pipe;
        private CursorOverlay _cursor;
        private CursorPipe _cursorPipe;
        private string _cursorPipeName;
        private int _cursorRetryAt;
        private int _cursorEvents;
        private uint? _childId;
        private string _agentPipe;
        private bool _connected;
        private bool _agentReady;
        private bool _agentTried;
        private int _agentAttempts;
        private DateTime _agentRetryAt = DateTime.MinValue;
        private bool _viewOnly = true;
        private bool _viewerShown;
        private bool _viewerInitialized;
        /// <summary>只读观察的输入屏蔽层（alpha≈1，盖在 RDP 视频区上）。</summary>
        private InputShield _shield;
        /// <summary>原生拖拽循环（WM_ENTERSIZEMOVE/EXITSIZEMOVE）进行中。</summary>
        private bool _nativeSizeMove;
        /// <summary>只读显示不抢前台：下一次 Show 用 SW_SHOWNOACTIVATE 语义。</summary>
        private bool _showNoActivate;
        /// <summary>头顶提示（分层窗口）。</summary>
        private TipWindow _tipWnd;
        /// <summary>控制遮罩（脉动辉光）。</summary>
        private BorderGlow _glow;
        /// <summary>只看应用（画中画跟随前台应用，pan/zoom）。</summary>
        private FluentButton _appOnlyButton;
        private bool _appOnly;
        private Rectangle _appRect;
        private bool _appRectValid;
        /// <summary>当前可见视频区（内容区坐标）：屏蔽层/提示/遮罩的基准。</summary>
        private Rectangle _videoRect;
        private System.Windows.Forms.Timer _fx;
        private double _fxPhase;
        // 相位按真实时间推进；若按 tick 累加 33ms，UI 掉帧时呼吸/换色会整体变慢。
        private readonly Stopwatch _fxClock = Stopwatch.StartNew();
        private System.Windows.Forms.Timer _appFocus;
        private DateTime _lastCursorAt = DateTime.MinValue;
        private bool _interrupted;
        private int _glowTicks;
        private string _glowError = "";
        private DateTime _reconnectAt = DateTime.MinValue;
        private bool _vncAutoDone;
        private uint? _lastChildId;
        /// <summary>子会话 id 是否由本进程创建/接管；false 表示是别的程序建的。</summary>
        private uint? _ownedChildId;
        /// <summary>当前子会话属于其他程序：可以观察，但退出时绝不能注销它。</summary>
        private bool _foreignChild;
        /// <summary>本进程刚刚发起过创建，下一次拿到的 id 就算自己的。</summary>
        private bool _expectOwnChild;
        private int _reconnectAttempts;
        private bool _plainTried;
        private RfbClientControl _rfbCtl;
        private bool _vncMode;
        private System.Windows.Forms.ContextMenuStrip _modeMenu;
        private System.Windows.Forms.ToolStripMenuItem _modeRdpItem;
        private System.Windows.Forms.ToolStripMenuItem _modeVncItem;
        private System.Windows.Forms.ToolStripMenuItem _menuHeadless;
        private bool _readyStatus;
        private bool _powerRequested;
        private bool _stopping;
        private bool _trayTipShown;
        private bool _isMaximized;
        private StartupQuarantine _startup;
        private bool _startupReleased = true;
        private DateTime _startupReleaseAt = DateTime.MinValue;
        private string _lastError;
        private ChildCredential _credential;
        private int _scalePercent = 100;
        private float _uiScale = 1f;

        // 画中画：画面贴边，没有外框留白；四角大热区、四边窄热区都可缩放
        private Rectangle _pipBounds = Rectangle.Empty;
        private int _grip = 24;   // 四角缩放热区边长（吸附范围）
        private double _aspect = 16.0 / 9.0;
        private DateTime _lastDownAt = DateTime.MinValue;
        private Point _lastDownPos = Point.Empty;
        private DateTime _lastCaptionDown = DateTime.MinValue;
        private bool _inSizeMove;      // 正在系统的移动/缩放循环里
        private PipZone _sizeZone;     // 从哪个角按下的（普通移动为 None）

        public HostForm(Options opt)
        {
            _opt = opt;
            // 明确给了桌面尺寸（--width/--height）就先按它定比例；连接后再由实际桌面覆盖
            if (opt.ExplicitSize && opt.Width > 0 && opt.Height > 0)
                _aspect = (double)opt.Width / opt.Height;
            Text = "cua · child session";
            Icon = Theme.AppIcon(false);
            FormBorderStyle = FormBorderStyle.None;
            AutoScaleMode = AutoScaleMode.None;
            StartPosition = FormStartPosition.Manual;
            BackColor = Theme.Window;
            ShowInTaskbar = false;
            MinimizeBox = true;
            MaximizeBox = true;

            Rectangle work = Screen.PrimaryScreen.WorkingArea;
            // 默认就是画中画小窗；几何在 ApplyDpi 后（已知 DPI/栏高）再算
            Bounds = work;
            WindowState = FormWindowState.Normal;

            _bar = new PipSurface
            {
                Owner = this,
                BackColor = Theme.Bar,
                Height = 56
            };
            _bar.Paint += delegate(object sender, PaintEventArgs e) { PaintBar(e.Graphics); };

            _title = new Label
            {
                Text = "cua child session",
                AutoSize = true,
                ForeColor = Theme.Text,
                BackColor = Color.Transparent,
                Font = Theme.Title(11f)
            };
            _meta = new Label
            {
                Text = "connecting...",
                AutoSize = false,
                AutoEllipsis = true,
                TextAlign = ContentAlignment.MiddleLeft,
                ForeColor = Theme.Muted,
                BackColor = Color.Transparent,
                Font = Theme.Ui(9f)
            };
            _statusPill = new StatusPill();
            _statusPill.SetState("只读观察 · 键鼠已屏蔽", Theme.Warn);

            _takeover = new FluentButton { Text = "接管控制", Accent = true };
            _release = new FluentButton { Text = "释放控制", Accent = false, Visible = false };
            _settings = new FluentButton { Text = "设置", Accent = false };
            _edge = new FluentButton { Text = "浏览器", Accent = false };
            _mode = new FluentButton { Text = "观察模式", Accent = false };

            _minimize = new FluentButton
            {
                Text = "\uE921",
                Font = Theme.Icon(8f),
                CornerRadius = 8,
                Ghost = true
            };
            _maximize = new FluentButton
            {
                Text = "\uE922",
                Font = Theme.Icon(8f),
                CornerRadius = 8,
                Ghost = true
            };
            _close = new FluentButton
            {
                Text = "\uE8BB",
                Font = Theme.Icon(8f),
                CornerRadius = 8,
                Ghost = true,
                Danger = true
            };
            _appOnlyButton = new FluentButton
            {
                Text = "只看应用",
                CornerRadius = 8,
                Ghost = true
            };
            _tips = new ToolTip();
            _tips.SetToolTip(_minimize, "最小化到任务栏");
            _tips.SetToolTip(_maximize, "最大化 / 还原（双击画面也可以）");
            _tips.SetToolTip(_close, "隐藏到托盘（子会话继续运行）");
            _tips.SetToolTip(_settings, "子会话设置");
            _tips.SetToolTip(_edge, "在子会话中打开独立浏览器（CuaEdge / CuaChrome）");
            _tips.SetToolTip(_mode, "在 RDP（老式直连）与 VNC（自研抓屏）观察模式间切换");
            _tips.SetToolTip(_statusPill, "画中画：任意位置拖动移动小窗，拖四边/四角自由缩放（Shift 锁比例），双击画面最大化");

            // 无边框窗口：按住标题栏空白处拖动 = 原生移动（含 Aero 贴边）；
            // 双击标题栏 = 最大化/还原。原生拖动会吃掉第二次点击，所以双击
            // 判定要自己做：按下时先比时间，再决定是拖动还是切换最大化。
            foreach (var c in new Control[] { _bar, _title, _meta, _statusPill })
            {
                c.MouseDown += (sdr, ev) =>
                {
                    if (ev.Button != MouseButtons.Left) return;
                    // 四角归缩放：别在这里抢成原生移动
                    if (ZoneOf(PointToClient(Cursor.Position)) != PipZone.None) return;
                    if (_lastCaptionDown != DateTime.MinValue &&
                        (DateTime.UtcNow - _lastCaptionDown).TotalMilliseconds <=
                        SystemInformation.DoubleClickTime)
                    {
                        _lastCaptionDown = DateTime.MinValue;
                        ToggleMaximize();
                        return;
                    }
                    _lastCaptionDown = DateTime.UtcNow;
                    Native.ReleaseCapture();
                    Native.SendMessage(Handle, 0xA1 /* WM_NCLBUTTONDOWN */, (IntPtr)2 /* HTCAPTION */, IntPtr.Zero);
                };
            }
            // 双击标题栏的最大化/还原走 WndProc 的 WM_NCLBUTTONDBLCLK：
            // 按住标题栏已经被转成原生拖动，WinForms 收不到第二次点击。

            // 统一紧凑尺寸：同宽同高、小一号字体、圆角收紧
            // 尺寸统一交给 LayoutBar（规避 DPI 自动缩放不一致）；这里只设字体
            foreach (var b in new FluentButton[] { _takeover, _release, _appOnlyButton, _settings, _edge, _mode })
            {
                b.Font = Theme.Ui(8f);
            }
            BuildModeMenu();
            _mode.Click += delegate
            {
                _modeMenu.Show(_mode, new Point(0, _mode.Height + 2));
            };

            _takeover.Click += delegate { SetViewOnly(false); };
            _release.Click += delegate { SetViewOnly(true); };
            _appOnlyButton.Click += delegate { SetAppOnly(!_appOnly); };
            _tips.SetToolTip(_appOnlyButton, "画中画只跟随前台应用（app-only）；再点一次看整个桌面");
            _settings.Click += delegate { OpenSettings(); };
            _edge.Click += delegate { OpenChildEdge(); };
            _minimize.Click += delegate { MinimizeViewer(); };
            _maximize.Click += delegate { ToggleMaximize(); };
            _close.Click += delegate { HideViewer(); };

            // 33ms 计时驱动遮罩透明度
            // 与提示文案；app-only 模式另有 320ms 前台轮询。
            _fx = new System.Windows.Forms.Timer { Interval = 33 };
            _fx.Tick += delegate
            {
                try
                {
                    _fxPhase = _fxClock.Elapsed.TotalMilliseconds;
                    if (Visible && _connected && _viewOnly) UpdateGlow(); else _glow?.Hide();
                    UpdateTip();
                }
                catch (Exception ex)
                {
                    _glowError = "fx: " + ex.GetBaseException().Message;
                }
            };
            _fx.Start();
            _appFocus = new System.Windows.Forms.Timer { Interval = 320 };
            _appFocus.Tick += delegate { PollAppFocus(); };
            _appFocus.Enabled = false;

            _bar.Controls.Add(_title);
            _bar.Controls.Add(_statusPill);
            _bar.Controls.Add(_meta);
            _bar.Controls.Add(_settings);
            _bar.Controls.Add(_edge);
            _bar.Controls.Add(_mode);
            _bar.Controls.Add(_takeover);
            _bar.Controls.Add(_release);
            _bar.Controls.Add(_appOnlyButton);
            _bar.Controls.Add(_minimize);
            _bar.Controls.Add(_maximize);
            _bar.Controls.Add(_close);
            _bar.Resize += delegate { LayoutBar(); };

            _content = new PipSurface { Owner = this, BackColor = Color.Black };
            _rdp = new SessionRdp();
            _rdp.Dock = DockStyle.None;
            _content.Controls.Add(_rdp);
            // 头顶提示：TipWindow（分层窗口，见 TipWindow.cs），随状态切换文案
            // （正在控制/用户接管/已被打断），由 _fx 计时渲染。
            Controls.Add(_content);
            Controls.Add(_bar);

            _poll = new System.Windows.Forms.Timer { Interval = 300 };
            _poll.Tick += delegate { Poll(); };

            // RDP 的画面窗口跑在另一个线程上（mstscax 自己起线程），它的鼠标消息
            // 根本不进本线程的消息泵，只能轮询左键状态补一次"按下"。
            _pipWatch = new System.Windows.Forms.Timer { Interval = 15 };
            _pipWatch.Tick += delegate { PollContentPress(); };

            Load += delegate
            {
                ApplyDpi();
                Rectangle? saved = LoadViewerBounds();
                if (saved.HasValue) _pipBounds = saved.Value;
                if (_pipBounds.IsEmpty) _pipBounds = DefaultPipBounds(Screen.PrimaryScreen.WorkingArea);
                if (!_isMaximized && _opt.View) Bounds = _pipBounds;
                LayoutShell();
                LayoutBar();
                InitTray();
                try { StartupQuarantine.RestoreStale(_opt.DataDir); } catch { }
                StartPipe();
                // Windows 11 hides new tray icons in the overflow area; say once
                // where the viewer went so "no icon" is not a mystery. Never let
                // a notification failure abort startup (it runs before StartPipe).
                // Start hidden on the background path: do not raise a tray
                // balloon either, otherwise the "zero-disturbance" start still
                // produces a notification. The balloon is useful only after an
                // explicit viewer session.
                if (_opt.View && !_opt.Preview && !_trayTipShown && _tray != null)
                {
                    _trayTipShown = true;
                    try
                    {
                        _tray.ShowBalloonTip(5000, "cua 子会话",
                            "关掉观察窗只会隐藏到托盘（Windows 11 在 ^ 溢出区），子会话继续运行；双击托盘图标可恢复。",
                            ToolTipIcon.Info);
                    }
                    catch { }
                }
                if (_opt.Preview)
                {
                    _connected = true;
                    _statusPill.SetState("预览模式", Theme.Accent);
                    _meta.Text = "no child session";
                    if (_opt.View) ShowViewer(true);
                    return;
                }
                if (_opt.View)
                {
                    ShowViewer(!_opt.Interactive);
                    _viewerInitialized = true;
                }
                BeginInvoke(new Action(delegate { Connect(true); }));
            };
            Resize += delegate
            {
                LayoutShell();
                LayoutBar();
                UpdateWindowGlyph();
                ApplyTopMost();
            };
            // 边框热区的缩放光标在 WndProc 的 WM_SETCURSOR 里给：只改当前光标，
            // 不改 Form.Cursor 属性——否则子控件会继承成拖拽光标，进画面还粘着。
            FormClosing += OnFormClosing;
            // Keep the child session awake while the host owns it. This is a
            // per-thread request; it is released in OnFormClosing. The API
            // returns zero when it cannot be set, so do not claim success.
            _powerRequested = Native.SetThreadExecutionState(
                Native.ES_CONTINUOUS | Native.ES_SYSTEM_REQUIRED) != 0;
            UpdateButtons();
        }

        protected override void WndProc(ref Message m)
        {
            // 标题栏按住是原生拖动（HTCAPTION），双击消息到不了 WinForms，
            // 这里补上"双击标题栏 = 最大化/还原"。
            if (m.Msg == WmNcLButtonDblClk && m.WParam.ToInt32() == HtCaption)
            {
                ToggleMaximize();
                return;
            }
            if (m.Msg == WmSizing)
            {
                ApplySizingRules(m);
                return;
            }
            if (m.Msg == WmEnterSizeMove)
            {
                // 原生拖拽/缩放循环开始：冻结 RDP 控件尺寸（mstscax 逐帧重排
                // 正是"拖拽不跟手"的根源），循环结束再一次性吸附到位。
                _nativeSizeMove = true;
                return;
            }
            if (m.Msg == WmExitSizeMove)
            {
                _nativeSizeMove = false;
                LayoutContent();
                return;
            }
            if (m.Msg == WmMouseActivate && _viewOnly)
            {
                // 只读观察：点击画面不抢前台（输入同时被屏蔽层挡在 mstscax 之外）
                m.Result = (IntPtr)MaNoActivate;
                return;
            }
            // 只有边框热区需要拖拽光标；画面内部一律交回子控件的默认光标
            if (m.Msg == WmSetCursor && m.WParam == Handle)
            {
                if (_inSizeMove && _sizeZone != PipZone.None)
                {
                    Cursor.Current = GestureCursor(_sizeZone);
                    m.Result = (IntPtr)1;
                    return;
                }
                PipZone zone = ZoneOf(PointToClient(Cursor.Position));
                Cursor.Current = zone == PipZone.None
                    ? Cursors.Default
                    : GestureCursor(zone);
                m.Result = (IntPtr)1;
                return;
            }
            base.WndProc(ref m);
        }

        protected override CreateParams CreateParams
        {
            get
            {
                CreateParams cp = base.CreateParams;
                cp.Style |= WsMinimizeBox | 0x02000000;   // WS_MINIMIZEBOX | WS_CLIPCHILDREN
                return cp;
            }
        }

        // Read-only observation must never steal focus, even for the instant
        // between Show() and the old foreground restore. WinForms uses
        // SW_SHOWNOACTIVATE when this returns true.
        protected override bool ShowWithoutActivation
        {
            get { return _showNoActivate; }
        }

        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);
            if (_showNoActivate) ApplyNoActivate(true);
        }

        private void ApplyDpi()
        {
            int dpi = (int)Native.GetDpiForWindow(Handle);
            if (dpi <= 0) dpi = 96;
            _uiScale = Math.Max(1f, dpi / 96f);
            _scalePercent = Math.Max(100, Math.Min(500, (int)Math.Round(dpi * 100.0 / 96.0)));
            _grip = Math.Max(20, (int)Math.Round(24 * _uiScale));
            ApplyChrome();

            int buttonHeight = Math.Max(30, (int)Math.Round(34 * _uiScale));
            _takeover.Size = new Size(Math.Max(96, (int)Math.Round(120 * _uiScale)), buttonHeight);
            _release.Size = _takeover.Size;
            _settings.Size = new Size(Math.Max(56, (int)Math.Round(68 * _uiScale)), buttonHeight);
            int iconWidth = Math.Max(32, (int)Math.Round(38 * _uiScale));
            _minimize.Size = new Size(iconWidth, buttonHeight);
            _maximize.Size = _minimize.Size;
            _close.Size = _minimize.Size;
            Native.ApplyDarkWindow(Handle);
        }

        /// <summary>角落热区：给斜向缩放光标并吞掉 WM_SETCURSOR，其余交还原控件。</summary>
        internal bool RelayCursor()
        {
            // 缩放循环里指针早就离开热区了，但光标要一直是斜向的
            if (_inSizeMove)
            {
                if (_sizeZone == PipZone.None) return false;
                Cursor.Current = GestureCursor(_sizeZone);
                return true;
            }
            PipZone zone = ZoneOf(PointToClient(Cursor.Position));
            if (zone == PipZone.None) return false;
            Cursor.Current = GestureCursor(zone);
            return true;
        }

        private void ApplyChrome()
        {
            _bar.Height = Math.Max(30, (int)Math.Round((_isMaximized ? 46 : 34) * _uiScale));
            _statusPill.Height = Math.Max(20, (int)Math.Round((_isMaximized ? 28 : 22) * _uiScale));
            _statusPill.Font = Theme.Ui(_isMaximized ? 9f : 8.5f, FontStyle.Bold);
            _statusPill.RefreshSize();
        }

        private void LayoutShell()
        {
            if (_bar == null || _content == null) return;
            int barHeight = _bar.Height;
            _bar.Bounds = new Rectangle(0, 0, ClientSize.Width, barHeight);
            int contentHeight = Math.Max(0, ClientSize.Height - barHeight);
            _content.Bounds = new Rectangle(0, barHeight, ClientSize.Width, contentHeight);
            LayoutContent();
        }

        private void LayoutContent()
        {
            if (_content == null || _rdp == null) return;
            Rectangle area = _content.ClientRectangle;
            if (area.Width <= 0 || area.Height <= 0) return;
            // 去抖：拖拽/缩放循环里冻结 RDP 控件尺寸（mstscax 逐帧重排
            // 正是"四边拖拽不跟手"的根源），循环结束再一次性吸附到位。
            bool frozen = _inSizeMove || _nativeSizeMove;
            Rectangle video;
            if (_appOnly && _appRectValid && _opt.Width > 0 && _opt.Height > 0)
            {
                // pan/zoom —— 桌面按 zoom 缩放并
                // 平移，让前台应用区域恰好铺满内容区。控件保持桌面纵横比，
                // SmartSizing 下桌面铺满控件，映射无黑边；交互输入由 mstscax
                // 自己按缩放映射，无需换算。
                double zoom = Math.Min(area.Width / (double)_appRect.Width,
                                        area.Height / (double)_appRect.Height);
                double cx = _appRect.Left + _appRect.Width / 2.0;
                double cy = _appRect.Top + _appRect.Height / 2.0;
                int x = (int)Math.Round(area.X + area.Width / 2.0 - cx * zoom);
                int y = (int)Math.Round(area.Y + area.Height / 2.0 - cy * zoom);
                video = new Rectangle(
                    x, y,
                    Math.Max(1, (int)Math.Round(_opt.Width * zoom)),
                    Math.Max(1, (int)Math.Round(_opt.Height * zoom)));
                if (!frozen) _rdp.Bounds = video;
                _videoRect = area;
            }
            else if (_opt.Width > 0 && _opt.Height > 0)
            {
                double aspect = (double)_opt.Width / _opt.Height;
                int width = area.Width;
                int height = (int)Math.Round(width / aspect);
                if (height > area.Height)
                {
                    height = area.Height;
                    width = (int)Math.Round(height * aspect);
                }
                width = Math.Max(1, width);
                height = Math.Max(1, height);
                video = new Rectangle(
                    area.X + (area.Width - width) / 2,
                    area.Y + (area.Height - height) / 2,
                    width,
                    height);
                if (!frozen)
                {
                    _rdp.Bounds = video;
                    if (_rfbCtl != null) _rfbCtl.Bounds = _rdp.Bounds;
                }
                _videoRect = _rdp.Visible || _rfbCtl == null ? _rdp.Bounds
                    : (_rfbCtl.Visible ? _rfbCtl.Bounds : video);
            }
            else
            {
                video = area;
                if (!frozen)
                {
                    _rdp.Bounds = area;
                    if (_rfbCtl != null) _rfbCtl.Bounds = area;
                }
                _videoRect = area;
            }
            if (frozen) return;
            UpdateShield();
            if (_cursor != null) _cursor.SyncLayout();
        }

        /// <summary>
        /// 只读观察的输入屏蔽层：alpha≈1 的分层子窗口盖在 RDP 视频区上，
        /// 鼠标/焦点从此进不了 mstscax（输入走程序化通道，
        /// ActiveX 只是渲染表面）。接管时移除，画面重新接收真实输入。
        /// </summary>
        private void UpdateShield()
        {
            if (_content == null || _rdp == null || !Visible ||
                (_vncMode && _rfbCtl == null))
            {
                _shield?.Hide();
                return;
            }
            // 视频区基准：app-only 时可见画面=整个内容区；其余模式=控件 bounds
            Rectangle video = _appOnly && _appRectValid
                ? _content.ClientRectangle
                : (_rfbCtl != null && _rfbCtl.Visible ? _rfbCtl.Bounds : _rdp.Bounds);
            if (video.Width <= 0 || video.Height <= 0)
            {
                _shield?.Hide();
                return;
            }
            try
            {
                if (_shield == null || !_shield.IsAlive)
                {
                    _shield?.Dispose();
                    _shield = new InputShield(_content.Handle);
                    // 只读 = 屏蔽层接住手势；接管 = 屏蔽层做输入路由，把鼠标
                    // 映射后交给 RDP 的 Input Capture Window（ActiveX 不再作为
                    // 真实命中目标：UI 捕获，然后程序化输入。
                    _shield.Press = delegate
                    {
                        Point p = PointToClient(Cursor.Position);
                        PipZone zone = ZoneOf(p);
                        if (zone != PipZone.None)
                        {
                            StartSystemDrag(HitTestOf(zone), Cursor.Position);
                            return true;
                        }
                        if (_viewOnly)
                        {
                            if (!_isMaximized) StartSystemDrag(HtCaption, Cursor.Position);
                            return true;   // 只读态画面中心也由宿主接管，绝不透给 RDP
                        }
                        return false;      // 接管态：交给 InputShield 转发给 RDP
                    };
                    _shield.DoubleClick = delegate
                    {
                        if (!_viewOnly) return false;   // 接管态双击要送给远端
                        ToggleMaximize();
                        return true;
                    };
                    // 屏蔽层铺满整个内容区（不只是视频矩形）：这样画面外的黑边、
                    // 四边热区也都由它接住，不会因为落在 PipSurface 上而漏掉缩放。
                    _shield.Hover = delegate
                    {
                        if (_inSizeMove && _sizeZone != PipZone.None)
                        {
                            Cursor.Current = GestureCursor(_sizeZone);
                            return;
                        }
                        PipZone hz = ZoneOf(PointToClient(Cursor.Position));
                        Cursor.Current = hz == PipZone.None
                            ? Cursors.Default
                            : GestureCursor(hz);
                    };
                }
                if (_vncMode && !_viewOnly)
                {
                    // RFB 模式没有 mstscax 的 Input Capture Window；接管时退回
                    // 原生 RFB 控件输入，屏蔽层只负责只读手势。
                    _shield.RouteInput = false;
                    _shield.InputTarget = IntPtr.Zero;
                    _shield.Hide();
                    return;
                }
                IntPtr inputTarget = IntPtr.Zero;
                if (!_viewOnly)
                {
                    try
                    {
                        ChildSessionApi.ClearCache(_rdp.Handle);
                        inputTarget = ChildSessionApi.InputHandle(_rdp.Handle);
                    }
                    catch { }
                    if (inputTarget == IntPtr.Zero)
                    {
                        // 输入窗口尚未建好/被重建：不要留一张挡住 RDP 的透明层，
                        // 先退回让 ActiveX 自己接真实输入，等下一次 Layout 再挂。
                        _shield.RouteInput = false;
                        _shield.InputTarget = IntPtr.Zero;
                        _shield.Hide();
                        return;
                    }
                }
                _shield.RouteInput = !_viewOnly;
                _shield.InputTarget = inputTarget;
                _shield.EnsureInputFocus = inputTarget == IntPtr.Zero
                    ? (Action)null
                    : delegate { try { _rdp.FocusInput(); } catch { } };
                _shield.Move(0, 0, Math.Max(1, _content.ClientSize.Width),
                    Math.Max(1, _content.ClientSize.Height));
                _shield.RaiseAbove(_rfbCtl != null && _rfbCtl.Visible ? _rfbCtl.Handle : _rdp.Handle);
                _shield.Show();
            }
            catch { }
        }

        /// <summary>DPI scale for the overlay art; the RDP picture is physical
        /// pixels, so a 150% window needs a 150% sprite to stay readable.</summary>
        internal float UiScale
        {
            get { return _uiScale; }
        }

        /// <summary>
        /// Child-desktop pixel -> screen pixel of the viewer's RDP surface.
        /// The control keeps the remote aspect ratio, so one scale covers both
        /// axes; the offset is the letterbox introduced by LayoutContent.
        /// Returns false before the desktop size is known (caller must not
        /// guess: a wrong position is worse than no cursor).
        /// </summary>
        internal bool TryMapChildPoint(int childX, int childY, out Point client)
        {
            client = Point.Empty;
            if (_content == null || _rdp == null) return false;
            if (_opt.Width <= 0 || _opt.Height <= 0) return false;
            Rectangle r = _rdp.Bounds;
            if (r.Width <= 0 || r.Height <= 0) return false;
            if (childX < 0 || childY < 0 || childX > _opt.Width || childY > _opt.Height) return false;
            int x = r.Left + (int)Math.Round(childX * (r.Width / (double)_opt.Width));
            int y = r.Top + (int)Math.Round(childY * (r.Height / (double)_opt.Height));
            client = new Point(x, y);
            return true;
        }

        /// <summary>The panel the cursor sprites are parented to (layered child
        /// windows are clipped by it and travel with the viewer, unlike a
        /// desktop-wide topmost popup).</summary>
        internal IntPtr CursorLayerParent
        {
            get { return _content.IsHandleCreated ? _content.Handle : IntPtr.Zero; }
        }

        /// <summary>
        /// Start the viewer-owned cursor once the child session id is known.
        /// Optional by design (`--no-cursor`): disabled means no overlay window
        /// and no pipe, i.e. exactly the pre-D-04 behaviour.
        /// </summary>
        private void EnsureCursorPipe()
        {
            if (!_opt.Cursor || _cursorPipe != null || !_childId.HasValue) return;
            _cursorPipeName = "cua-cursor-" + _childId.Value;
            _cursorPipe = new CursorPipe(_cursorPipeName, delegate(int x, int y, bool click)
            {
                _cursorEvents++;
                _lastCursorAt = DateTime.UtcNow;
                if (IsDisposed || !IsHandleCreated) return;
                try
                {
                    BeginInvoke(new Action(delegate
                    {
                        if (_cursor != null) _cursor.MoveTo(x, y, click);
                    }));
                }
                catch (InvalidOperationException) { }
            });
            _cursorPipe.Start();
        }

        private void EnsureCursor()
        {
            if (!_opt.Cursor || _cursor != null || !_childId.HasValue) return;
            // the pipe outlives the overlay: a DPI/handle rebuild must not
            // drop events or rebind the same pipe name while the old listener
            // is still winding down
            EnsureCursorPipe();
            try
            {
                _cursor = new CursorOverlay(this);
                _cursor.SetVisible(Visible && WindowState != FormWindowState.Minimized);
            }
            catch (Exception ex)
            {
                // the viewer may still be hidden (no window handle yet) when
                // the child id arrives; Poll retries, so keep the message for
                // the next attempt instead of failing the seat
                _cursor = null;
                _lastError = "cursor overlay: " + ex.GetBaseException().Message;
                try
                {
                    File.AppendAllText(Path.Combine(_opt.DataDir, "cursor-error.log"),
                        DateTime.Now.ToString("o") + " " + ex.GetBaseException() + Environment.NewLine);
                }
                catch { }
            }
        }

        private void RebuildCursor()
        {
            if (_cursor != null)
            {
                _cursor.Dispose();
                _cursor = null;
            }
            EnsureCursor();
        }

        private void StopCursor()
        {
            if (_cursorPipe != null)
            {
                _cursorPipe.Stop();
                _cursorPipe = null;
            }
            if (_cursor != null)
            {
                _cursor.Dispose();
                _cursor = null;
            }
        }

        private void PaintBar(Graphics g)
        {
            using (var brush = new SolidBrush(Theme.Bar))
                g.FillRectangle(brush, _bar.ClientRectangle);
            using (var pen = new Pen(Theme.Border))
                g.DrawLine(pen, 0, _bar.Height - 1, _bar.Width, _bar.Height - 1);
        }

        /// <summary>
        /// 摆放子控件按**屏幕坐标**比较：窗口从左/下边缩放时右边缘不动，按钮屏幕位置
        /// 其实没变，但客户区坐标变了；照旧赋值会让每个按钮都重排重画一次。
        /// </summary>
        private bool Place(Control control, int left, int top)
        {
            Point want = _bar.PointToScreen(new Point(left, top));
            if (control.PointToScreen(Point.Empty) == want) return false;
            control.Location = new Point(left, top);
            return true;
        }

        private void LayoutBar()
        {
            if (_bar == null || _title == null) return;
            // 统一尺寸必须在布局时强制覆写：控件在构造期设置的 Size 会被
            // WinForms 按 DPI 逐个自动缩放，加入父容器的时机不同导致高低不一。
            int ubw = 0;
            foreach (var b in new FluentButton[] { _takeover, _release, _appOnlyButton, _settings, _edge, _mode })
            {
                ubw = Math.Max(ubw, TextRenderer.MeasureText(b.Text, b.Font).Width + 14);
            }
            int ubh = Math.Min((int)Math.Round(25 * _uiScale),
                _bar.Height - (int)Math.Round(8 * _uiScale));
            ubh = Math.Max(18, ubh);
            int wbw = (int)Math.Round(ubh * 1.15); // 左右钮（窗口控制）更窄
            foreach (var b in new FluentButton[] { _takeover, _release, _appOnlyButton, _settings, _edge, _mode })
            {
                b.Size = new Size(ubw, ubh);
            }
            foreach (var b in new FluentButton[] { _minimize, _maximize, _close })
            {
                b.Size = new Size(wbw, ubh);
            }
            int pad = Math.Max(8, (int)Math.Round(10 * _uiScale));
            int gap = Math.Max(2, (int)Math.Round(4 * _uiScale));
            int barWidth = _bar.ClientSize.Width;

            // 画中画：标题栏只留必要的东西（状态、接管、窗口按钮）。
            // 最大化时按宽度分层放回次要控件，接管/窗口按钮永不挤掉。
            bool pip = !_isMaximized;
            _title.Visible = !pip && barWidth >= (int)Math.Round(330 * _uiScale);
            _meta.Visible = !pip && barWidth >= (int)Math.Round(700 * _uiScale);
            _edge.Visible = !pip && barWidth >= (int)Math.Round(880 * _uiScale);
            _mode.Visible = _edge.Visible;
            _settings.Visible = !pip && barWidth >= (int)Math.Round(700 * _uiScale);
            _statusPill.Visible = barWidth >= (int)Math.Round(430 * _uiScale);

            bool moved = false;
            int buttonTop = Math.Max(0, (_bar.Height - _takeover.Height) / 2);
            int right = barWidth - pad;
            var stack = new FluentButton[]
            {
                _close, _maximize, _minimize, _mode,
                _viewOnly ? _takeover : _release, _appOnlyButton, _settings, _edge
            };
            foreach (var b in stack)
            {
                if (!b.Visible) continue;
                int want = right - b.Width;
                if (Place(b, want, buttonTop)) moved = true;
                right = want - gap;
            }

            int left = pad;
            int titleTop = Math.Max(0, (_bar.Height - _title.Height) / 2);
            int pillTop = Math.Max(0, (_bar.Height - _statusPill.Height) / 2);
            // 左侧状态胶囊：放不下就让位给按钮，绝不叠压
            if (_statusPill.Visible && _statusPill.Width + gap > right - pad)
                _statusPill.Visible = false;
            if (_title.Visible)
            {
                if (Place(_title, left, titleTop)) moved = true;
                left = _title.Right + gap;
            }
            if (_statusPill.Visible)
            {
                if (Place(_statusPill, left, pillTop)) moved = true;
                left = _statusPill.Right + gap;
            }
            if (_meta.Visible)
            {
                _meta.Left = left;
                _meta.Top = titleTop;
                _meta.Height = _title.Height;
                _meta.Width = Math.Max(0, right - left);
            }

            // 子控件挪过位置就把标题栏立刻重画一次：否则旧位置要等下一帧才被
            // 擦掉，缩放时能看到按钮"变宽/拖影"一闪。
            if (moved)
            {
                _bar.Invalidate();
                _bar.Update();
            }
        }

        private void InitTray()
        {
            _trayMenu = new ContextMenuStrip
            {
                ShowImageMargin = false,
                BackColor = Theme.Bar,
                ForeColor = Theme.Text,
                Font = Theme.Ui(9f),
                Padding = new Padding(0, 6, 0, 6),
                Renderer = new TrayMenuRenderer(),
                DropShadowEnabled = true
            };
            // "打开观察窗" is the look-only entry point: it always comes back
            // in the shielded 只读 observation mode. Restoring the previous
            // 接管 state here meant a double-click on the tray revived the
            // RDP ActiveX with input enabled, and mstscax then warped the
            // user's cursor to wherever the child-session agent moved the
            // session pointer. Takeover stays an explicit menu/header action.
            _trayMenu.Items.Add(MenuItem("打开观察窗", delegate { ShowViewer(true); }));
            _trayMenu.Items.Add(MenuItem("子会话设置…", OpenSettings));
            _trayMenu.Items.Add(MenuItem("在子会话打开浏览器", OpenChildEdge));
            _trayMenu.Items.Add(MenuItem("观察模式：RDP (子会话)", delegate { SwitchViewMode(false); }));
            _trayMenu.Items.Add(MenuItem("观察模式：VNC (子会话)", delegate { SwitchViewMode(true); }));
            _menuHeadless = new System.Windows.Forms.ToolStripMenuItem("下次启动后自动关闭路由（无头模式）");
            _menuHeadless.Checked = VncHelper.HeadlessAutoDisable;
            _menuHeadless.Click += delegate
            {
                VncHelper.HeadlessAutoDisable = !_menuHeadless.Checked;
                _menuHeadless.Checked = VncHelper.HeadlessAutoDisable;
            };
            _trayMenu.Items.Add(_menuHeadless);
            _trayMenu.Items.Add(new ToolStripSeparator());
            _menuTakeover = MenuItem("接管控制", delegate { ShowViewer(false); });
            _menuRelease = MenuItem("释放控制", delegate { ShowViewer(true); });
            _trayMenu.Items.Add(_menuTakeover);
            _trayMenu.Items.Add(_menuRelease);
            _trayMenu.Items.Add(new ToolStripSeparator());
            _menuStart = MenuItem("启动子会话", delegate { StartFromSettings(); });
            _menuRestart = MenuItem("重新启动子会话…", delegate { RestartFromSettings(); });
            _menuLogoff = MenuItem("注销子会话…", delegate { LogoffFromSettings(); });
            _menuExit = MenuItem("注销并退出观察器…", delegate { ExitFromSettings(); });
            _trayMenu.Items.Add(_menuStart);
            _trayMenu.Items.Add(_menuRestart);
            _trayMenu.Items.Add(_menuLogoff);
            _trayMenu.Items.Add(new ToolStripSeparator());
            _trayMenu.Items.Add(_menuExit);
            _trayMenu.Opening += delegate { UpdateTrayMenu(); };
            foreach (ToolStripItem item in _trayMenu.Items)
            {
                if (item is ToolStripSeparator)
                    item.Margin = new Padding(0, 3, 0, 3);
                else
                {
                    item.Padding = new Padding(16, 5, 16, 5);
                    ((ToolStripMenuItem)item).TextAlign = ContentAlignment.MiddleCenter;
                }
            }
            _trayMenu.Opened += delegate { TrayMenuRenderer.RoundCorners(_trayMenu, 8); };
            _trayMenu.SizeChanged += delegate { TrayMenuRenderer.RoundCorners(_trayMenu, 8); };

            _tray = new NotifyIcon
            {
                Icon = Theme.AppIcon(true),
                Text = "cua child session",
                Visible = true,
                ContextMenuStrip = _trayMenu
            };
            // Double-click = "show me the child session", never "give me
            // control". Opening in 接管 mode activated the RDP ActiveX and
            // made it sync the host cursor to the child-session pointer.
            _tray.DoubleClick += delegate { ShowViewer(true); };
            UpdateTrayMenu();
            UpdateTrayText();
            PromoteTrayIcon();
        }

        /// <summary>
        /// The tray icon is the "session is alive" indicator and must be visible
        /// in every mode (viewer shown or hidden). Windows 11 files new icons
        /// into the overflow area; Explorer keeps that per icon under
        /// HKCU\Control Panel\NotifyIconSettings, so mark ours promoted and
        /// re-add it once to apply. Best effort: a locked-down shell just keeps
        /// the icon in the overflow, never breaks startup.
        /// </summary>
        private void PromoteTrayIcon()
        {
            try
            {
                string exe = Process.GetCurrentProcess().MainModule.FileName;
                bool changed = false;
                using (var root = Microsoft.Win32.Registry.CurrentUser.OpenSubKey(
                           @"Control Panel\NotifyIconSettings", true))
                {
                    if (root == null) return;
                    foreach (string name in root.GetSubKeyNames())
                    {
                        using (var sub = root.OpenSubKey(name, true))
                        {
                            if (sub == null) continue;
                            if (!string.Equals(sub.GetValue("ExecutablePath") as string, exe,
                                    StringComparison.OrdinalIgnoreCase))
                                continue;
                            object promoted = sub.GetValue("IsPromoted");
                            if (!(promoted is int) || (int)promoted != 1)
                            {
                                sub.SetValue("IsPromoted", 1, Microsoft.Win32.RegistryValueKind.DWord);
                                changed = true;
                            }
                        }
                    }
                }
                if (changed && _tray != null)
                {
                    // re-add so Explorer re-reads the setting for this icon
                    _tray.Visible = false;
                    _tray.Visible = true;
                }
            }
            catch { }
        }

        private static ToolStripMenuItem MenuItem(string text, Action action)
        {
            var item = new ToolStripMenuItem(text);
            item.Click += delegate { action(); };
            return item;
        }

        private void UpdateTrayMenu()
        {
            if (_trayMenu == null) return;
            _menuTakeover.Enabled = _viewOnly;
            _menuRelease.Enabled = !_viewOnly;
            _menuStart.Enabled = !SessionConnected;
            _menuRestart.Enabled = SessionConnected;
            _menuLogoff.Enabled = SessionConnected;
            _menuExit.Enabled = SessionConnected;
        }

        private void UpdateTrayText()
        {
            if (_tray == null) return;
            string id = _childId.HasValue ? _childId.Value.ToString() : "—";
            _tray.Text = "cua child session · session " + id +
                         (_viewOnly ? " · view only" : " · user control");
        }

        private void StartPipe()
        {
            try
            {
                _pipe = new HostPipe(_opt.HostPipe, this);
                _pipe.Start();
            }
            catch (Exception ex)
            {
                Fail("host pipe: " + ex.GetBaseException().Message);
            }
        }

        private void Connect(bool initial)
        {
            if (_connected) return;
            try
            {
                if (!ChildSessionApi.IsEnabled())
                    throw new InvalidOperationException(
                        "Child Sessions are disabled. Run `cua session setup` as administrator once, then sign out and back in.");
                bool fromPolicy;
                if (ChildSessionApi.IsRemoteDesktopDisabled(out fromPolicy))
                    throw new InvalidOperationException(
                        "Remote Desktop host is disabled" + (fromPolicy ? " by policy" : "") +
                        ". Enable Remote Desktop in Settings > System > Remote Desktop.");
                if (ChildSessionApi.IsRdpWrapperInstalled())
                    throw new InvalidOperationException(
                        "RDP Wrapper is installed. It is incompatible with Windows Child Sessions; uninstall it first.");

                try { _credential = CredentialStore.Load(); }
                catch (Exception ex) { SetError("saved credential is unreadable: " + ex.GetBaseException().Message); }

                if (!_opt.KeepStartup)
                {
                    try
                    {
                        _startup = new StartupQuarantine(_opt.DataDir);
                        _startup.Activate();
                        _startupReleased = false;
                        _startupReleaseAt = DateTime.MinValue;
                    }
                    catch (Exception ex)
                    {
                        _startup = null;
                        _startupReleased = true;
                        _lastError = "startup quarantine failed: " + ex.GetBaseException().Message;
                    }
                }
                else
                {
                    _startup = null;
                    _startupReleased = true;
                }

                Size size = SetChildSize(ChildSize());
                UpdateMeta();
                _statusPill.SetState("正在创建子会话", Theme.Accent);
                LayoutBar();
                _expectOwnChild = true;
                _rdp.Connect(size, _scalePercent, _credential);
                _poll.Start();
            }
            catch (Exception ex)
            {
                string message = "start child session failed: " + ex.GetBaseException().Message;
                if (initial) Fail(message);
                else
                {
                    SetError(message);
                    _statusPill.SetState("启动失败", Theme.Warn);
                    UpdateMeta();
                    WriteState();
                }
            }
        }

        /// <summary>
        /// 子会话桌面尺寸一旦确定，观察窗就按这个宽高比缩放（画中画留黑边），
        /// 所以它不跟随画中画小窗，仍取整块工作区：远端分辨率不因窗口变小而降级。
        /// </summary>
        private Size ChildSize()
        {
            if (_opt.ExplicitSize)
                return EvenSize(_opt.Width, _opt.Height);

            Rectangle work = Screen.PrimaryScreen.WorkingArea;
            return EvenSize(work.Width, work.Height - _bar.Height);
        }

        /// <summary>记录子会话桌面尺寸并重排内容（比例由它决定）。</summary>
        private Size SetChildSize(Size size)
        {
            _opt.Width = size.Width;
            _opt.Height = size.Height;
            if (size.Width > 0 && size.Height > 0)
                _aspect = (double)size.Width / size.Height;
            LayoutContent();
            return size;
        }

        private static Size EvenSize(int width, int height)
        {
            width = Math.Max(640, Math.Min(8192, width));
            height = Math.Max(480, Math.Min(8192, height));
            if ((width & 1) != 0) width--;
            if ((height & 1) != 0) height--;
            return new Size(width, height);
        }

        private void Poll()
        {
            if (_stopping) return;
            // The tray icon means "this child session is alive" and must never
            // stay hidden, whether the viewer is showing or hidden.
            if (_tray != null && !_tray.Visible)
            {
                try { _tray.Visible = true; } catch { }
            }
            int state = _rdp.Connected;
            if (state == 2)
            {
                _statusPill.SetState("正在连接子会话", Theme.Accent);
                return;
            }
            if (state == 0)
            {
                if (_connected)
                {
                    uint? lastSession = _childId;
                    _lastChildId = lastSession ?? _lastChildId;
                    _connected = false;
                    _childId = null;
                    _agentPipe = null;
                    _agentReady = false;
                    _agentTried = false;
                    _agentAttempts = 0;
                    _agentRetryAt = DateTime.MinValue;
                    _viewerInitialized = false;
                    _readyStatus = false;
                    _statusPill.SetState("子会话已断开", Theme.Warn);
                    UpdateMeta();
                    WriteState();
                    if (!_opt.Preview && lastSession.HasValue &&
                        !ChildSessionApi.SessionExists(lastSession.Value))
                        StopSession();
                    // Self-heal: the WTS session may still exist while the viewer
                    // link dropped (e.g. the routing flag was flipped after
                    // creation) — schedule a full reconnect.
                    _reconnectAt = DateTime.UtcNow.AddSeconds(10);
                    // The session and its agent are still alive — keep the state
                    // fields so `cua child`/`cua vnc` keep working even though the
                    // viewer link is down.
                    if (lastSession.HasValue && ChildSessionApi.SessionExists(lastSession.Value))
                    {
                        _childId = lastSession;
                        _agentPipe = "cua-child-agent-" + lastSession.Value;
                    }
                }
                // Self-heal reconnect (only while the link is down): RDP resumes
                // the disconnected same-user session and the normal flow
                // re-attaches the agent.
                uint? healId = _lastChildId ?? ChildSessionApi.TryGetId();
                if (!_opt.Preview && DateTime.UtcNow >= _reconnectAt &&
                    healId.HasValue && ChildSessionApi.SessionExists(healId.Value))
                {
                    _reconnectAttempts++;
                    // 路由开关关闭后 ConnectToChildSession 机制整体失效——重连不可
                    // 能成功。3 次失败后自动切到 VNC 观察方式并停止重试。
                    if (_reconnectAttempts >= 3 && !_plainTried)
                    {
                        // 标准 RDP（不带子会话属性）重连：恢复断开的同用户子会话
                        // 显示器——RDP 优先恢复同用户断开会话，不影响控制台。
                        _plainTried = true;
                        _statusPill.SetState("标准 RDP 重连子会话", Theme.Accent);
                        try
                        {
                            Size size = SetChildSize(ChildSize());
                            _rdp.Connect(size, _scalePercent, _credential, false);
                        }
                        catch { }
                        _reconnectAt = DateTime.UtcNow.AddSeconds(15);
                        return;
                    }
                    if (_reconnectAttempts >= 3 && _plainTried)
                    {
                        // 标准 RDP 重连也会终结子会话（单会话策略）——
                        // 无显示器状态下无画面可看；任务与自动化继续运行。
                        _reconnectAt = DateTime.MaxValue;
                        _statusPill.SetState("子会话已无显示器（无头运行）", Theme.Warn);
                        return;
                    }
                    _reconnectAt = DateTime.UtcNow.AddSeconds(15);
                    _statusPill.SetState("重连子会话", Theme.Accent);
                    try
                    {
                        Size size = SetChildSize(ChildSize());
                        _rdp.Connect(size, _scalePercent, _credential, !_plainTried);
                        _lastError = null;
                        WriteState();
                    }
                    catch (Exception ex)
                    {
                        _lastError = "reconnect: " + ex.GetBaseException().Message;
                    }
                }
                return;
            }


            if (!_connected)
            {
                _connected = true;
                _reconnectAt = DateTime.MinValue;
                _reconnectAttempts = 0;
                _plainTried = false;
                _childId = null;
                _agentPipe = null;
                _agentReady = false;
                _agentTried = false;
                _agentAttempts = 0;
                _agentRetryAt = DateTime.MinValue;
                _viewerInitialized = false;
                _readyStatus = false;
            }

            // The RDP client can report Connected before Windows publishes the
            // child session id. Keep polling instead of dereferencing a null id.
            if (!_childId.HasValue)
            {
                // 路由开关关闭后 WTSGetChildSessionId 不再返回子会话 id，
                // 因此重连时优先使用断开前记住的 id。
                uint? found = _lastChildId ?? ChildSessionApi.TryGetId();
                if (found.HasValue)
                {
                    // Ownership: created by us just now, remembered from a previous
                    // link, or already adopted. Anything else was created by another
                    // program and must not be logged off on exit.
                    bool own = _expectOwnChild || _lastChildId.HasValue || _ownedChildId == found;
                    if (own)
                    {
                        _ownedChildId = found;
                        _foreignChild = false;
                        _expectOwnChild = false;
                    }
                    else
                    {
                        _foreignChild = true;
                        SetError("子会话 " + found.Value + " 由其他程序创建：可以观察，但退出时不会注销它");
                    }
                }
                _childId = found;
                if (!_childId.HasValue)
                {
                    _statusPill.SetState("已连接 · 等待子会话", Theme.Accent);
                    UpdateMeta();
                    WriteState();
                    return;
                }
                _agentPipe = "cua-child-agent-" + _childId.Value;
                EnsureCursor();
                UpdateMeta();
            }

            if (_childId.HasValue && _opt.Cursor)
            {
                // the viewer may have no window on the first poll (host started
                // hidden), and a DPI change recreates the form handle, taking
                // the layered children down with it. Rebuild rather than lose
                // the pointer for the rest of the session.
                EnsureCursorPipe();
                if (_cursor == null)
                {
                    if (unchecked(Environment.TickCount - _cursorRetryAt) >= 0)
                    {
                        _cursorRetryAt = Environment.TickCount + 2000;
                        EnsureCursor();
                    }
                }
                else if (!_cursor.IsAlive)
                {
                    RebuildCursor();
                }
            }

            // DPI 变化会重建窗体句柄，分层屏蔽子窗口随之消失——按需重建，
            // 否则只读模式要等到下一次布局才有输入保护。
            if (_viewOnly && _viewerShown) UpdateShield();

            if (!_viewerInitialized)
            {
                _viewerInitialized = true;
                if (_opt.View) ShowViewer(!_opt.Interactive);
                else HideViewer();
            }

            if (!_agentReady && !_agentTried && DateTime.UtcNow >= _agentRetryAt)
            {
                _agentTried = true;
                _agentAttempts++;
                _statusPill.SetState("启动子会话 agent", Theme.Accent);
                bool launched = false;
                if (AgentPipeAlive(_agentPipe))
                {
                    // A reconnect reuses a session whose previous agent survived
                    // the viewer drop — its pipe is already serving; do not
                    // launch a second one (CreateNamedPipeW would collide).
                    _agentReady = true;
                    _lastError = null;
                    launched = true;
                }
                else
                {
                    // Stale agents from before the drop would own the pipe name
                    // and break the fresh agent — clear them first.
                    foreach (var pr in System.Diagnostics.Process.GetProcessesByName("cua"))
                    {
                        try { if (pr.SessionId == _childId.Value) pr.Kill(); } catch { }
                    }
                    try
                    {
                        TaskLauncher.Launch(_childId.Value, _opt.CuaExe, _opt.DataDir, _opt.DataDir);
                        launched = true;
                    }
                    catch (Exception ex)
                    {
                        // The child session can be published before Task Scheduler
                        // accepts RunEx for it. Retry briefly instead of failing the seat.
                        if (_agentAttempts < 20)
                        {
                            _agentTried = false;
                            _agentRetryAt = DateTime.UtcNow.AddMilliseconds(500);
                            _lastError = "agent launch pending: " + ex.GetBaseException().Message;
                        }
                        else
                        {
                            SetError("agent launch failed: " + ex.GetBaseException().Message);
                        }
                    }
                }

                if (launched)
                {
                    _agentReady = WaitForAgent(_agentPipe);
                    if (_agentReady)
                    {
                        _lastError = null;
                    }
                    else if (_agentAttempts < 6)
                    {
                        _agentTried = false;
                        _agentRetryAt = DateTime.UtcNow.AddMilliseconds(800);
                        _lastError = "agent did not answer; retrying " + _agentPipe;
                    }
                    else
                    {
                        SetError("agent did not answer on " + _agentPipe);
                    }
                }
                UpdateMeta();
                WriteState();
            }

            if (_agentReady)
            {
                if (!_readyStatus)
                {
                    _readyStatus = true;
                    SetViewOnly(_viewOnly);
                    UpdateButtons();
                    if (!_startupReleased) _startupReleaseAt = DateTime.UtcNow.AddSeconds(20);
                }
            }
            else
            {
                _statusPill.SetState("子会话已连接 · agent 未就绪", Theme.Warn);
            }
            if (!_startupReleased && _startupReleaseAt != DateTime.MinValue &&
                DateTime.UtcNow >= _startupReleaseAt)
                ReleaseStartupQuarantine();
            if (_cursor != null)
                _cursor.SetVisible(Visible && WindowState != FormWindowState.Minimized);
            LayoutBar();
        }

        private void ReleaseStartupQuarantine()
        {
            if (_startup == null || _startupReleased) return;
            try
            {
                _startup.Restore();
                _startupReleased = true;
                _startupReleaseAt = DateTime.MinValue;
                _startup = null;
            }
            catch (Exception ex)
            {
                _lastError = "startup restore failed: " + ex.GetBaseException().Message;
            }
        }

        private bool AgentPipeAlive(string pipeName)
        {
            if (string.IsNullOrEmpty(pipeName)) return false;
            try
            {
                using (var pipe = new System.IO.Pipes.NamedPipeClientStream(".", pipeName,
                    System.IO.Pipes.PipeDirection.InOut))
                {
                    pipe.Connect(300);
                    byte[] request = Encoding.UTF8.GetBytes("{\"op\":\"ping\"}\n");
                    pipe.Write(request, 0, request.Length);
                    pipe.Flush();
                    byte[] response = new byte[4096];
                    int n = pipe.Read(response, 0, response.Length);
                    return n > 0;
                }
            }
            catch
            {
                return false;
            }
        }

        private bool WaitForAgent(string pipeName)
        {
            if (string.IsNullOrEmpty(pipeName)) return false;
            for (int i = 0; i < 40; i++)
            {
                try
                {
                    using (var pipe = new System.IO.Pipes.NamedPipeClientStream(".", pipeName,
                        System.IO.Pipes.PipeDirection.InOut))
                    {
                        pipe.Connect(500);
                        byte[] request = Encoding.UTF8.GetBytes("{\"op\":\"ping\"}\n");
                        pipe.Write(request, 0, request.Length);
                        pipe.Flush();
                        byte[] response = new byte[4096];
                        int n = pipe.Read(response, 0, response.Length);
                        return n > 0;
                    }
                }
                catch
                {
                    Thread.Sleep(250);
                }
            }
            return false;
        }

        /// 子会话内启动 tvnserver（抓子会话桌面），并在主会话打开 viewer。
        /// flag 关闭后观察窗链路已死，这是用户唯一能看见子会话的方式。
        private void StartChildServerAndMainViewer()
        {
            try
            {
                if (!_childId.HasValue || string.IsNullOrEmpty(_agentPipe))
                {
                    SetError("看子会话需要先启动子会话");
                    return;
                }
                VncHelper.EnsureServerInChild(_agentPipe);
                VncHelper.LaunchViewerHere();
                _lastError = null;
            }
            catch (Exception ex)
            {
                SetError("vnc: " + ex.GetBaseException().Message);
            }
        }

        /// 观察窗模式切换：RDP 与 VNC（子会话 RFB）无缝切换。
        /// VNC 模式不依赖路由开关，flag 关闭后的唯一可用观察方式。
        private void BuildModeMenu()
        {
            _modeMenu = new System.Windows.Forms.ContextMenuStrip
            {
                                BackColor = Theme.Bar,
                ForeColor = Theme.Text,
                Font = Theme.Ui(9f),
                ShowImageMargin = false,
                Renderer = new TrayMenuRenderer(),
                DropShadowEnabled = true
            };
            _modeRdpItem = new System.Windows.Forms.ToolStripMenuItem("RDP（ActiveX 直连）")
            {
                Checked = !_vncMode
            };
            _modeRdpItem.Click += delegate { SwitchViewMode(false); };
            _modeVncItem = new System.Windows.Forms.ToolStripMenuItem("VNC（自研抓屏）")
            {
                Checked = _vncMode
            };
            _modeVncItem.Click += delegate { SwitchViewMode(true); };
            _modeMenu.Items.Add(_modeRdpItem);
            _modeMenu.Items.Add(_modeVncItem);
        }

        /// 设置对话框改动后同步托盘菜单的勾选状态
        /// 子会话是否在运行（供设置对话框动态文案/立即生效用）
        /// 主会话 VNC 视图（子会话内的 tvnviewer）是否在运行
        public bool IsChildRunning
        {
            get { return _childId.HasValue; }
        }

        /// 关闭子会话内的主会话 VNC 视图（tvnviewer）

        public void SyncTrayToggleStates()
        {
            if (_menuHeadless != null)
            {
                _menuHeadless.Checked = VncHelper.HeadlessAutoDisable;
            }
        }

        private void SwitchViewMode(bool vnc)
        {
            try
            {
                _vncMode = vnc;
                if (vnc)
                {
                    if (!_childId.HasValue)
                    {
                        SetError("VNC 模式需要先启动子会话");
                        return;
                    }
                    VncHelper.EnsureChildRfbServer(_childId.Value, _opt.CuaExe, _opt.DataDir);
                    if (_rfbCtl == null)
                    {
                        _rfbCtl = new RfbClientControl();
                        _content.Controls.Add(_rfbCtl);
                    }
                    _rfbCtl.Bounds = _rdp.Bounds;
                    _rfbCtl.Visible = true;
                    _rfbCtl.BringToFront();
                    _rfbCtl.Connect(5901);
                    _rdp.Visible = false;
                    _statusPill.SetState("观察模式：VNC (子会话)", Theme.Accent);
                }
                else
                {
                    _rfbCtl?.Disconnect();
                    _rfbCtl.Visible = false;
                    _rdp.Visible = true;
                    _rdp.BringToFront();
                    _statusPill.SetState("观察模式：RDP", Theme.Accent);
                }
                if (_modeRdpItem != null)
                {
                    _modeRdpItem.Checked = !vnc;
                    _modeVncItem.Checked = vnc;
                }
                UpdateMeta();
                UpdateShield();
                _lastError = null;
            }
            catch (Exception ex)
            {
                SetError("切换观察模式: " + ex.GetBaseException().Message);
            }
        }

        private void ShowViewer(bool viewOnly)
        {
            if (InvokeRequired)
            {
                BeginInvoke(new Action<bool>(ShowViewer), viewOnly);
                return;
            }
            try
            {
                // 只读显示不抢前台（不激活窗口）：接管显示仍然激活
                _showNoActivate = viewOnly;
                // 只读观察也留任务栏按钮：只有托盘图标时用户切不回来，
                // 屏蔽态还会被当成"程序没开"。
                if (!Visible) ShowInTaskbar = true;
                Opacity = 1;
                WindowState = FormWindowState.Normal;
                if (_pipBounds.IsEmpty) _pipBounds = DefaultPipBounds(Screen.PrimaryScreen.WorkingArea);
                // a minimized/hidden window can report the -32000 parked rect
                // (or a caption-sized 237x39 box); never let that become the
                // remembered PiP geometry, or every later show lands off-screen
                if (_pipBounds.Width < 400 || _pipBounds.Height < 260 ||
                    _pipBounds.X < -10000 || _pipBounds.Y < -10000)
                    _pipBounds = DefaultPipBounds(Screen.PrimaryScreen.WorkingArea);
                Bounds = _isMaximized ? Screen.PrimaryScreen.WorkingArea : _pipBounds;
                if (IsHandleCreated) ApplyNoActivate(viewOnly);
                Show();
                ApplyTopMost();
                LayoutShell();
                LayoutBar();
                SetViewOnly(viewOnly);
                _viewerShown = true;
                if (!viewOnly) Activate();
                if (_cursor != null) _cursor.SetVisible(WindowState != FormWindowState.Minimized);
                if (_viewOnly) _pipWatch.Start();
                WriteState();
            }
            catch (Exception ex)
            {
                SetError("show viewer: " + ex.GetBaseException().Message);
            }
        }

        private void HideViewer()
        {
            if (InvokeRequired)
            {
                BeginInvoke(new Action(HideViewer));
                return;
            }
            Hide();
            ShowInTaskbar = false;
            _viewerShown = false;
            _pipWatch.Stop();
            if (_cursor != null) _cursor.SetVisible(false);
            ApplyTopMost();
            WriteState();
            if (!_trayTipShown && _tray != null)
            {
                _trayTipShown = true;
                _tray.ShowBalloonTip(3000, "cua 子会话",
                    "观察窗已隐藏到托盘。子会话仍在运行，双击托盘图标或右键菜单可恢复。",
                    ToolTipIcon.Info);
            }
        }

        private void MinimizeViewer()
        {
            if (!Visible) return;
            WindowState = FormWindowState.Minimized;
        }

        private void ToggleMaximize()
        {
            if (!_isMaximized) _pipBounds = Bounds;   // 记住画中画的当前位置
            _isMaximized = !_isMaximized;
            ApplyChrome();                            // 画中画的标题栏更矮
            if (WindowState == FormWindowState.Minimized)
                WindowState = FormWindowState.Normal;
            if (_isMaximized)
            {
                Bounds = Screen.PrimaryScreen.WorkingArea;
            }
            else
            {
                if (_pipBounds.IsEmpty) _pipBounds = DefaultPipBounds(Screen.PrimaryScreen.WorkingArea);
                Bounds = _pipBounds;
            }
            ApplyTopMost();
            LayoutShell();
            LayoutBar();
            UpdateWindowGlyph();
            // 只读观察（最大化/还原）不抢前台；接管时的还原才激活
            if (Visible && !_viewOnly) Activate();
        }

        /// <summary>
        /// 观察窗是普通窗口：不置顶、不悬浮在其他应用之上。观察窗宿主
        /// 窗口由前台应用切换/最小化自然决定 z 序，cua 这里保持同样语义。
        /// </summary>
        private void ApplyTopMost()
        {
            if (TopMost) TopMost = false;
        }

        /// <summary>
        /// WS_EX_NOACTIVATE is stronger than the WinForms flag: clicks inside
        /// the read-only viewer cannot pull the whole host to the foreground.
        /// It is removed before takeover so the user can type into the child.
        /// </summary>
        private void ApplyNoActivate(bool on)
        {
            if (!IsHandleCreated) return;
            const int GWL_EXSTYLE = -20;
            const long WS_EX_NOACTIVATE = 0x08000000L;
            long style = (long)Native.GetWindowLongPtr(Handle, GWL_EXSTYLE);
            style = on ? (style | WS_EX_NOACTIVATE) : (style & ~WS_EX_NOACTIVATE);
            Native.SetWindowLongPtr(Handle, GWL_EXSTYLE, new IntPtr(style));
        }

        private void UpdateWindowGlyph()
        {
            if (_maximize == null) return;
            _maximize.Text = _isMaximized ? "\uE923" : "\uE922";
            _tips?.SetToolTip(_maximize, _isMaximized ? "还原窗口（双击画面）" : "最大化窗口（双击画面）");
        }

        private void SetViewOnly(bool viewOnly)
        {
            if (InvokeRequired)
            {
                BeginInvoke(new Action<bool>(SetViewOnly), viewOnly);
                return;
            }
            _viewOnly = viewOnly;
            _showNoActivate = viewOnly;
            ApplyNoActivate(viewOnly);
            try
            {
                // 缩放/重连会让 mstscax 重建隐藏的输入窗口，缓存句柄可能已失效——
                // 只读必须真的挡住输入，所以每次都重新解析再设禁用状态。
                ChildSessionApi.ClearCache(_rdp.Handle);
                _rdp.SetInputBlocked(viewOnly);
            }
            catch { }
            UpdateShield();
            if (viewOnly)
            {
                _interrupted = false;
                _statusPill.SetState("只读观察", Theme.Warn);
            }
            else
            {
                // agent 光标遥测仍新鲜时用户接管 =
                // 打断了正在进行的自动操作。
                _interrupted = AgentCursorFresh();
                _statusPill.SetState(
                    _interrupted ? "已被用户打断" : "正在控制", Theme.Accent);
                if (Visible)
                {
                    Activate();
                    ReassertInput();
                }
                HideSessionCursorPreview();
            }
            if (_pipWatch != null)
            {
                if (viewOnly && _viewerShown) _pipWatch.Start();
                else _pipWatch.Stop();
            }
            UpdateShield();   // ReassertInput 可能重建了 Input Capture Window，重新绑定目标
            UpdateButtons();
            LayoutBar();
            WriteState();
        }

        /// <summary>
        /// 接管控制时重新启用 RDP 的 Input Capture Window。窗口一缩放，mstscax
        /// 会重建这个隐藏子窗口；旧句柄上残留的禁用状态正是"只有最大化全屏才点
        /// 得动"的典型症状，所以接管/缩放之后都重新解析并启用一次。
        /// </summary>
        private void ReassertInput()
        {
            if (_viewOnly) return;
            try
            {
                ChildSessionApi.ClearCache(_rdp.Handle);
                _rdp.SetInputBlocked(false);
                _rdp.FocusInput();
            }
            catch { }
        }

        // ---------------- 控制遮罩 / 头顶提示 / 被打断提示 / app-only ----------------

        private bool AgentCursorFresh()
        {
            return _opt.Cursor && _childId.HasValue &&
                   (DateTime.UtcNow - _lastCursorAt).TotalSeconds < 8;
        }

        /// <summary>
        /// 头顶提示：
        /// 接管 = 用户接管/被打断提示；只读 + agent 光标遥测新鲜 = 正在控制。
        /// </summary>
        private void UpdateTip()
        {
            if (_content == null || _rdp == null) return;
            string text = null;
            bool alert = false;
            if (!_viewOnly)
            {
                text = _interrupted ? "已被用户打断 · 自动操作暂停" : "用户接管中";
                alert = true;
            }
            else if (_connected && AgentCursorFresh())
            {
                text = "cua 正在控制子会话 · 点击「接管控制」暂停";
            }
            if (_tipWnd == null || !_tipWnd.IsAlive)
            {
                _tipWnd?.Dispose();
                _tipWnd = new TipWindow(_content.Handle);
            }
            bool blink = (_fxPhase % 1200.0) < 600.0;
            _tipWnd.Render(_content.Handle, _videoRect, text, blink, alert, _uiScale);
        }

        /// <summary>
        /// 控制遮罩：agent 在控制时沿视频区
        /// 四边画 12px 辉光，透明度按 900ms 周期 0.35↔0.65 正弦脉动。
        /// </summary>
        private void UpdateGlow()
        {
            _glowTicks++;
            if (_content == null || _rdp == null)
            {
                _glow?.Hide();
                return;
            }
            Rectangle v = _videoRect.Width > 0 ? _videoRect : _content.ClientRectangle;
            try
            {
                if (_glow == null || !_glow.IsAlive)
                {
                    _glow?.Dispose();
                    _glow = new BorderGlow(_content.Handle);
                }
                // 控制遮罩/浏览器 shield 双相位：呼吸 2.8s（透明度+亮度）、
                // 色相循环 9s（青→紫→粉→金）
                double breatheT = (_fxPhase % 2800.0) / 2800.0;
                double tintT = (_fxPhase % 9000.0) / 9000.0;
                _glow.Render(_content.Handle, v, breatheT, tintT, _uiScale);
                _glow.Show();   // ULW 只合成不显示：隐藏窗口必须显式 Show
            }
            catch (Exception ex)
            {
                _glowError = ex.GetBaseException().Message;
            }
            WriteState();
        }

        /// <summary>
        /// 只看应用（app-only）：经 agent 管道轮询子会话前台窗口 rect，
        /// LayoutContent 据此 pan/zoom 让应用铺满画面。
        /// </summary>
        private void PollAppFocus()
        {
            if (!_appOnly || !_childId.HasValue || !_connected) return;
            string reply = QueryAgentForeground();
            if (string.IsNullOrEmpty(reply))
            {
                if (_appRectValid) { _appRectValid = false; LayoutContent(); }
                return;
            }
            try
            {
                var ser = new System.Web.Script.Serialization.JavaScriptSerializer();
                var dict = ser.Deserialize<Dictionary<string, object>>(reply);
                var rect = dict != null && dict.ContainsKey("rect") ? dict["rect"] as System.Collections.ArrayList : null;
                if (rect == null || rect.Count < 4)
                {
                    if (_appRectValid) { _appRectValid = false; LayoutContent(); }
                    return;
                }
                int l = Convert.ToInt32(rect[0]);
                int t = Convert.ToInt32(rect[1]);
                int r = Convert.ToInt32(rect[2]);
                int b = Convert.ToInt32(rect[3]);
                if (r - l <= 0 || b - t <= 0)
                {
                    if (_appRectValid) { _appRectValid = false; LayoutContent(); }
                    return;
                }
                _appRect = new Rectangle(l, t, r - l, b - t);
                
                _appRectValid = true;
                LayoutContent();
            }
            catch { }
        }

        private string QueryAgentForeground()
        {
            try
            {
                if (!_childId.HasValue) return null;
                using (var pipe = new System.IO.Pipes.NamedPipeClientStream(
                    ".", "cua-child-agent-" + _childId.Value,
                    System.IO.Pipes.PipeDirection.InOut, System.IO.Pipes.PipeOptions.None))
                {
                    pipe.Connect(200);
                    var bytes = Encoding.UTF8.GetBytes("{\"op\":\"foreground\"}\n");
                    pipe.Write(bytes, 0, bytes.Length);
                    pipe.Flush();
                    using (var reader = new StreamReader(pipe, Encoding.UTF8))
                    {
                        return reader.ReadToEnd();
                    }
                }
            }
            catch { return null; }
        }

        private void SetAppOnly(bool on)
        {
            _appOnly = on;
            _appOnlyButton.Text = on ? "看整个桌面" : "只看应用";
            _appFocus.Enabled = on && _childId.HasValue;
            if (!on) _appRectValid = false;
            LayoutContent();
            UpdateTip();
            WriteState();
        }

        /// <summary>
        /// 用户接管时通知子会话 preview 宿主收起持久 AI 光标：
        /// 接管后 AI 光标让位给真实光标）。UDP 一次性送达，失败即忽略。
        /// </summary>
        private void HideSessionCursorPreview()
        {
            try
            {
                if (!_childId.HasValue) return;
                string sf = Path.Combine(_opt.DataDir, "preview",
                    "preview-" + _childId.Value + ".json");
                if (!File.Exists(sf)) return;
                var ser = new System.Web.Script.Serialization.JavaScriptSerializer();
                var dict = ser.Deserialize<Dictionary<string, object>>(File.ReadAllText(sf));
                if (dict == null || !dict.ContainsKey("port")) return;
                int port = Convert.ToInt32(dict["port"]);
                using (var udp = new System.Net.Sockets.UdpClient())
                {
                    udp.Connect("127.0.0.1", port);
                    var bytes = Encoding.UTF8.GetBytes("{\"phase\":\"cursor_hide\"}");
                    udp.Send(bytes, bytes.Length);
                }
            }
            catch { }
        }

        // ---------------- 画中画：默认几何 / 手势 ----------------

        // ---------------- 画中画：默认几何 / 手势 ----------------

        /// <summary>默认画中画：右下角一块按子会话比例的小窗（画面贴边，无外框）。</summary>
        private Rectangle DefaultPipBounds(Rectangle work)
        {
            int width = (int)Math.Round(work.Width * 0.28);
            width = Math.Max(MinPipWidth(), Math.Min(work.Width - 16, width));
            int height = HeightForWidth(width);
            int margin = Math.Max(12, (int)Math.Round(24 * _uiScale));
            return new Rectangle(
                Math.Max(work.Left + margin, work.Right - width - margin),
                Math.Max(work.Top + margin, work.Bottom - height - margin),
                width,
                height);
        }

        /// <summary>再小也要放得下接管按钮和三个窗口按钮。</summary>
        private int MinPipWidth()
        {
            return Math.Max(300, (int)Math.Round(300 * _uiScale));
        }

        /// <summary>画中画位置存盘：下次打开观察窗还在原地，不用每次重新摆。</summary>
        private string ViewerGeometryPath()
        {
            return Path.Combine(_opt.DataDir, "viewer.json");
        }

        private Rectangle? LoadViewerBounds()
        {
            try
            {
                var d = Json.Parse(File.ReadAllText(ViewerGeometryPath()));
                int x = Json.Int(d, "x", int.MinValue);
                int y = Json.Int(d, "y", int.MinValue);
                int width = Json.Int(d, "width", 0);
                int height = Json.Int(d, "height", 0);
                if (width < MinPipWidth() || height < _bar.Height + 120) return null;
                Rectangle screen = SystemInformation.VirtualScreen;
                if (x + width < screen.Left + 96 || x > screen.Right - 96 ||
                    y + height < screen.Top + 48 || y > screen.Bottom - 48)
                    return null;   // 换过显示器/分辨率，旧位置没意义
                return new Rectangle(x, y, width, height);
            }
            catch
            {
                return null;
            }
        }

        private void SaveViewerBounds()
        {
            try
            {
                File.WriteAllText(ViewerGeometryPath(), Json.Serialize(
                    new Dictionary<string, object>
                    {
                        { "x", Bounds.X },
                        { "y", Bounds.Y },
                        { "width", Bounds.Width },
                        { "height", Bounds.Height }
                    }));
            }
            catch { }
        }

        /// <summary>窗口高度：内容按子会话比例算，再加标题栏与边框带。</summary>
        private int HeightForWidth(int width)
        {
            double aspect = _aspect > 0 ? _aspect : 16.0 / 9.0;
            int chromeH = _bar.Height;
            int contentWidth = Math.Max(1, width);
            return chromeH + Math.Max(1, (int)Math.Round(contentWidth / aspect));
        }

        /// <summary>
        /// 命中热区：四角用较大的 _grip 做斜向缩放，四边用较窄的 edge 带；
        /// 其余区域留给拖动移动。最大化时不进入任何缩放热区。
        /// </summary>
        private PipZone ZoneOf(Point p)
        {
            if (OverBarButton(p)) return PipZone.None;   // 标题栏按钮优先，别被热区吃掉
            if (_isMaximized) return PipZone.None;
            int corner = _grip;
            int edge = Math.Max(4, (int)Math.Round(8 * _uiScale));
            bool cLeft = p.X < corner;
            bool cRight = p.X >= ClientSize.Width - corner;
            bool cTop = p.Y < corner;
            bool cBottom = p.Y >= ClientSize.Height - corner;
            if (cLeft && cTop) return PipZone.Left | PipZone.Top;
            if (cRight && cTop) return PipZone.Right | PipZone.Top;
            if (cLeft && cBottom) return PipZone.Left | PipZone.Bottom;
            if (cRight && cBottom) return PipZone.Right | PipZone.Bottom;
            if (p.X < edge) return PipZone.Left;
            if (p.X >= ClientSize.Width - edge) return PipZone.Right;
            if (p.Y < edge) return PipZone.Top;
            if (p.Y >= ClientSize.Height - edge) return PipZone.Bottom;
            return PipZone.None;
        }

        /// <summary>该点是否落在标题栏某个可见按钮上（坐标已是窗口客户区）。</summary>
        private bool OverBarButton(Point p)
        {
            if (_bar == null) return false;
            foreach (var b in new FluentButton[]
            {
                _close, _maximize, _minimize, _mode,
                _viewOnly ? _takeover : _release, _settings, _edge
            })
            {
                if (!b.Visible) continue;
                Rectangle r = b.Bounds;
                r.Offset(_bar.Left, _bar.Top);
                if (r.Contains(p)) return true;
            }
            return false;
        }

        private bool InContent(Point p)
        {
            return _content != null && _content.Visible && _content.Bounds.Contains(p);
        }

        private bool IsDoubleClick(Point cursor)
        {
            DateTime now = DateTime.UtcNow;
            Size tolerance = SystemInformation.DoubleClickSize;
            bool hit = (now - _lastDownAt).TotalMilliseconds <= SystemInformation.DoubleClickTime
                       && Math.Abs(cursor.X - _lastDownPos.X) <= Math.Max(1, tolerance.Width / 2)
                       && Math.Abs(cursor.Y - _lastDownPos.Y) <= Math.Max(1, tolerance.Height / 2);
            _lastDownAt = hit ? DateTime.MinValue : now;
            _lastDownPos = cursor;
            return hit;
        }

        /// <summary>
        private void PollContentPress()
        {
            if (_stopping || IsDisposed || !Visible) return;
            bool down = (Native.GetAsyncKeyState(0x01) & 0x8000) != 0;
            if (!down)
            {
                _watchDown = false;
                return;
            }
            if (_watchDown) return;
            _watchDown = true;

            Point cursor = Cursor.Position;
            Point p = PointToClient(cursor);

            // 只读 + 屏蔽层在场：这次按下已由屏蔽层事件处理（拖动/缩放/双击），
            // 轮询不再重复起手势——否则屏蔽层和轮询各来一次。
            if (_viewOnly && _shield != null && _shield.IsAlive && _shield.Visible) return;

            // 四角：交给系统的缩放循环。画面（RDP 窗口）经常盖到角落，那些按下
            // 落在别的线程上，过滤器收不到，只能靠这里拦。
            PipZone zone = ZoneOf(p);
            if (zone != PipZone.None)
            {
                StartSystemDrag(HitTestOf(zone), cursor);
                return;
            }

            // 接管控制时画面里的点击归子会话，别抢
            if (!_viewOnly) return;
            if (!InContent(p) || OverBarButton(p)) return;

            // 双击最大化/还原在最大化状态下也要能用（此时不做拖动）
            if (IsDoubleClick(cursor))
            {
                ToggleMaximize();
                return;
            }
            if (_isMaximized) return;
            StartSystemDrag(HtCaption, cursor);
        }

        private static PipZone ZoneOfHitTest(int hitTest)
        {
            switch (hitTest)
            {
                case HtLeft: return PipZone.Left;
                case HtRight: return PipZone.Right;
                case HtTop: return PipZone.Top;
                case HtBottom: return PipZone.Bottom;
                case HtTopLeft: return PipZone.Left | PipZone.Top;
                case HtTopRight: return PipZone.Right | PipZone.Top;
                case HtBottomLeft: return PipZone.Left | PipZone.Bottom;
                case HtBottomRight: return PipZone.Right | PipZone.Bottom;
                default: return PipZone.None;
            }
        }

        private static int HitTestOf(PipZone zone)
        {
            bool left = (zone & PipZone.Left) != 0;
            bool right = (zone & PipZone.Right) != 0;
            bool top = (zone & PipZone.Top) != 0;
            bool bottom = (zone & PipZone.Bottom) != 0;
            if (left && top) return HtTopLeft;
            if (right && top) return HtTopRight;
            if (left && bottom) return HtBottomLeft;
            if (right && bottom) return HtBottomRight;
            if (left) return HtLeft;
            if (right) return HtRight;
            if (top) return HtTop;
            if (bottom) return HtBottom;
            return 0 /* HTNOWHERE */;
        }

        /// <summary>
        /// 标题栏/内容区表面的边框手势入口。InputShield 只盖内容区，
        /// 顶边、上角和 bar 左右边要靠这里的 WM_LBUTTONDOWN 接住。
        /// </summary>
        internal bool TryBeginFrameGesture(Point screenPoint)
        {
            if (!Visible || IsDisposed) return false;
            PipZone zone = ZoneOf(PointToClient(screenPoint));
            if (zone == PipZone.None) return false;
            StartSystemDrag(HitTestOf(zone), screenPoint);
            return true;
        }

        /// <summary>
        /// 交给系统的移动/缩放循环（WM_NCLBUTTONDOWN + 命中码）。窗口和所有子控件
        /// 由窗口管理器整体搬运：比逐帧 SetWindowPos 平滑，也不会有"按钮相对标题栏
        /// 抖一下"的观感。
        /// </summary>
        private void StartSystemDrag(int hitTest, Point cursor)
        {
            _sizeZone = ZoneOfHitTest(hitTest);
            _inSizeMove = true;
            try
            {
                Native.ReleaseCapture();
                int lparam = ((cursor.Y & 0xFFFF) << 16) | (cursor.X & 0xFFFF);
                Native.SendMessage(Handle, 0xA1 /* WM_NCLBUTTONDOWN */, (IntPtr)hitTest, (IntPtr)lparam);
            }
            catch { }
            finally
            {
                _inSizeMove = false;
                _sizeZone = PipZone.None;
                Cursor.Current = Cursors.Default;
                LayoutContent();      // 拖拽结束：把冻结的 RDP 尺寸吸附到新窗口
            }
            if (!_isMaximized && WindowState == FormWindowState.Normal && Visible)
            {
                _pipBounds = Bounds;
                SaveViewerBounds();
            }
            WriteState();
            ReassertInput();      // 缩放后 mstscax 可能重建了输入窗口
        }

        /// <summary>
        /// 系统缩放循环里限制最小尺寸；按住 Shift 时锁子会话比例（画面不留黑边）。
        /// </summary>
        private void ApplySizingRules(Message m)
        {
            int edge = m.WParam.ToInt32();
            Native.RECT r = (Native.RECT)System.Runtime.InteropServices.Marshal
                .PtrToStructure(m.LParam, typeof(Native.RECT));
            int minW = MinPipWidth();
            int minH = _bar.Height + 120;
            bool anchorLeft = edge == 1 || edge == 4 || edge == 7;    // LEFT / TOPLEFT / BOTTOMLEFT
            bool anchorTop = edge == 3 || edge == 4 || edge == 5;     // TOP / TOPLEFT / TOPRIGHT
            int w = r.Right - r.Left;
            int h = r.Bottom - r.Top;
            if (w < minW)
            {
                if (anchorLeft) r.Left = r.Right - minW; else r.Right = r.Left + minW;
                w = minW;
            }
            if (h < minH)
            {
                if (anchorTop) r.Top = r.Bottom - minH; else r.Bottom = r.Top + minH;
                h = minH;
            }
            if ((Native.GetAsyncKeyState(0x10 /* VK_SHIFT */) & 0x8000) != 0)
            {
                double aspect = _aspect > 0 ? _aspect : 16.0 / 9.0;
                int wantH = _bar.Height + (int)Math.Round(w / aspect);
                if (wantH < minH)
                {
                    wantH = minH;
                    w = (int)Math.Round((wantH - _bar.Height) * aspect);
                }
                if (anchorTop) r.Top = r.Bottom - wantH; else r.Bottom = r.Top + wantH;
                if (anchorLeft) r.Left = r.Right - w; else r.Right = r.Left + w;
            }
            System.Runtime.InteropServices.Marshal.StructureToPtr(r, m.LParam, false);
            m.Result = (IntPtr)1;
        }

        private static Rectangle ClampToScreen(Rectangle b)
        {
            Rectangle v = SystemInformation.VirtualScreen;
            const int keep = 96;   // 至少留一条可抓回来的边
            if (b.Right < v.Left + keep) b.X = v.Left + keep - b.Width;
            if (b.Left > v.Right - keep) b.X = v.Right - keep;
            if (b.Bottom < v.Top + keep) b.Y = v.Top + keep - b.Height;
            if (b.Top > v.Bottom - keep) b.Y = v.Bottom - keep;
            return b;
        }

        private static Cursor GestureCursor(PipZone zone)
        {
            bool left = (zone & PipZone.Left) != 0;
            bool right = (zone & PipZone.Right) != 0;
            bool top = (zone & PipZone.Top) != 0;
            bool bottom = (zone & PipZone.Bottom) != 0;
            if ((left && top) || (right && bottom)) return Cursors.SizeNWSE;
            if ((right && top) || (left && bottom)) return Cursors.SizeNESW;
            if (left || right) return Cursors.SizeWE;
            if (top || bottom) return Cursors.SizeNS;
            return Cursors.Default;
        }

        private void UpdateButtons()
        {
            _takeover.Visible = _viewOnly;
            _release.Visible = !_viewOnly;
            _takeover.Enabled = _viewOnly;
            _release.Enabled = !_viewOnly;
            _edge.Enabled = SessionConnected;
            LayoutBar();
            UpdateTrayMenu();
            UpdateTrayText();
        }

        /// 托盘菜单文案随会话状态动态变化
        private void SyncTrayTexts()
        {
            if (_menuStart == null) return;
            bool running = _childId.HasValue;
            _menuStart.Text = running
                ? "子会话运行中（session " + _childId.Value + "）"
                : "启动子会话";
            _menuStart.Enabled = !running;
            _menuRestart.Enabled = running;

        }

        private void UpdateMeta()
        {
            string id = _childId.HasValue ? _childId.Value.ToString() : "—";
            string cred = _credential != null ? " · 已保存凭据" : " · 自动登录";
            string startup = (_startup != null && !_startupReleased) ? " · 启动项隔离" : "";
            _meta.Text = "session " + id + "  ·  " + _opt.Width + "×" + _opt.Height +
                         "  ·  " + _scalePercent + "%" + cred + startup;
            LayoutBar();
            UpdateTrayText();
            SyncTrayTexts();
        }

        internal bool SessionConnected
        {
            get { return _connected && _childId.HasValue; }
        }

        internal bool ViewOnly
        {
            get { return _viewOnly; }
        }

        internal string SessionSummary
        {
            get
            {
                string id = _childId.HasValue ? _childId.Value.ToString() : "—";
                return "Session " + id + " · " + _opt.Width + "×" + _opt.Height +
                       " · " + _scalePercent + "% · " +
                       (_viewOnly ? "只读观察" : "用户控制");
            }
        }

        internal string CredentialSummary
        {
            get
            {
                return _credential != null
                    ? "凭据：Windows Credential Manager（" + _credential.UserName + "）"
                    : "凭据：Windows 自动登录（PIN/Hello 账户建议运行 `cua session login`）";
            }
        }

        internal bool AgentReady
        {
            get { return _agentReady; }
        }

        internal string EdgeSummary
        {
            get
            {
                var d = MergedEdgeStatus();
                string profile = Json.Str(d, "profile");
                if (string.IsNullOrEmpty(profile))
                    profile = Path.Combine(_opt.DataDir, "browser", ProfileKindName(d));
                bool exists = Directory.Exists(profile);
                string exe = Json.Str(d, "browser_exe");
                if (string.IsNullOrEmpty(exe)) exe = Json.Str(d, "edge_exe");
                string kindLabel = string.Equals(Json.Str(d, "browser"), "chrome", StringComparison.OrdinalIgnoreCase) ? "Chrome" : "Edge";
                string exeName = kindLabel == "Chrome" ? "chrome.exe" : "msedge.exe";
                string edge;
                if (string.IsNullOrEmpty(exe))
                {
                    edge = "未安装";
                }
                else
                {
                    string version = null;
                    try
                    {
                        if (File.Exists(exe))
                            version = FileVersionInfo.GetVersionInfo(exe).FileVersion;
                    }
                    catch { }
                    edge = string.IsNullOrEmpty(version) ? exeName + "（版本未知）" : kindLabel + " " + version;
                }
                string cdp = "未开启";
                object cdpObj;
                if (d.TryGetValue("cdp", out cdpObj) && cdpObj is Dictionary<string, object>)
                {
                    int port = Json.Int((Dictionary<string, object>)cdpObj, "port", 0);
                    if (port > 0) cdp = "127.0.0.1:" + port;
                }
                return kindLabel + " profile：" + profile + (exists ? "" : "（未创建）") + Environment.NewLine +
                       "版本：" + edge + Environment.NewLine +
                       "状态：" + EdgeStateText(d) + Environment.NewLine +
                       "CDP：" + cdp + "（仅浏览器运行时）";
            }
        }

        private static string ProfileKindName(Dictionary<string, object> d)
        {
            string kind = Json.Str(d, "profile_kind");
            if (!string.IsNullOrEmpty(kind)) return kind;
            return string.Equals(Json.Str(d, "browser"), "chrome", StringComparison.OrdinalIgnoreCase)
                ? "CuaChrome" : "CuaEdge";
        }

        private static string EdgeStateText(Dictionary<string, object> d)
        {
            string lockfile = Json.Str(d, "lockfile");
            object holdersObj;
            if (d.TryGetValue("holders", out holdersObj) && holdersObj is IList)
            {
                var holders = (IList)holdersObj;
                if (holders.Count > 0)
                {
                    var first = holders[0] as Dictionary<string, object>;
                    string text = "被占用";
                    if (first != null)
                        text += "：PID " + Json.Int(first, "pid", 0) +
                                "（session " + Json.Int(first, "session", 0) + "）";
                    if (holders.Count > 1) text += "，另有 " + (holders.Count - 1) + " 个进程";
                    return text;
                }
            }
            if (lockfile == "locked" || lockfile == "unknown")
                return "lockfile " + lockfile + "，未识别持有者";
            return "空闲";
        }

        private static int HolderCount(Dictionary<string, object> d)
        {
            object holdersObj;
            return d.TryGetValue("holders", out holdersObj) && holdersObj is IList
                ? ((IList)holdersObj).Count
                : 0;
        }

        private Dictionary<string, object> EdgeStatus()
        {
            var r = RunCua("edge --status", 15000);
            try
            {
                return Json.Parse(r.Stdout);
            }
            catch
            {
                return new Dictionary<string, object>();
            }
        }

        private Dictionary<string, object> ChildEdgeStatus()
        {
            var r = RunCua("child edge --status", 20000);
            try
            {
                return Json.Parse(r.Stdout);
            }
            catch
            {
                return new Dictionary<string, object>();
            }
        }

        /// The host may not be allowed to read command lines of the child
        /// session's Edge processes. Merge the main-session view with the child
        /// agent's view so holders and lock state are complete.
        private Dictionary<string, object> MergedEdgeStatus()
        {
            var main = EdgeStatus();
            var child = ChildEdgeStatus();
            if (child.Count == 0) return main;
            var merged = new Dictionary<string, object>(main);
            merged["holders"] = MergeHolders(main, child);
            merged["lockfile"] = PreferredLock(
                Json.Str(main, "lockfile"), Json.Str(child, "lockfile"));
            object cdpObj;
            if (child.TryGetValue("cdp", out cdpObj) && cdpObj is Dictionary<string, object>)
                merged["cdp"] = cdpObj;
            if (string.IsNullOrEmpty(Json.Str(merged, "profile")))
                merged["profile"] = Json.Str(child, "profile");
            if (string.IsNullOrEmpty(Json.Str(merged, "browser_exe")))
                merged["browser_exe"] = Json.Str(child, "browser_exe");
            if (string.IsNullOrEmpty(Json.Str(merged, "browser")))
                merged["browser"] = Json.Str(child, "browser");
            if (string.IsNullOrEmpty(Json.Str(merged, "profile_kind")))
                merged["profile_kind"] = Json.Str(child, "profile_kind");
            return merged;
        }

        private static object[] MergeHolders(
            Dictionary<string, object> a, Dictionary<string, object> b)
        {
            var list = new List<object>();
            var seen = new HashSet<int>();
            Collect(a);
            Collect(b);
            return list.ToArray();

            void Collect(Dictionary<string, object> d)
            {
                object v;
                if (!d.TryGetValue("holders", out v) || !(v is IList)) return;
                foreach (object item in (IList)v)
                {
                    var h = item as Dictionary<string, object>;
                    if (h == null) continue;
                    int pid = Json.Int(h, "pid", 0);
                    if (pid > 0 && seen.Add(pid)) list.Add(h);
                }
            }
        }

        private static string PreferredLock(string a, string b)
        {
            if (a == "locked" || a == "unknown") return a;
            if (b == "locked" || b == "unknown") return b;
            return !string.IsNullOrEmpty(a) ? a : b;
        }

        internal void OpenChildEdgeFromSettings()
        {
            OpenChildEdge();
        }

        private void OpenChildEdge()
        {
            if (!SessionConnected)
            {
                MessageBox.Show(this, "子会话未连接。先启动子会话，再打开浏览器。",
                    "cua · 浏览器", MessageBoxButtons.OK, MessageBoxIcon.Information);
                return;
            }
            if (!_agentReady)
            {
                MessageBox.Show(this, "子会话 agent 尚未就绪，请稍等或查看状态。",
                    "cua · 浏览器", MessageBoxButtons.OK, MessageBoxIcon.Information);
                return;
            }
            Cursor previous = Cursor;
            try
            {
                Cursor = Cursors.WaitCursor;
                var r = RunCua("child edge --wait-ms 20000", 30000);
                if (r.ExitCode != 0)
                {
                    MessageBox.Show(this, "打开子会话 Edge 失败：\n\n" + CuaDetail(r),
                        "cua · 浏览器", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                }
            }
            finally
            {
                Cursor = previous;
            }
        }

        internal void BackupEdgeProfileFromSettings()
        {
            var d = MergedEdgeStatus();
            string profile = Json.Str(d, "profile");
            if (string.IsNullOrEmpty(profile))
                profile = Path.Combine(_opt.DataDir, "browser", ProfileKindName(d));
            if (!Directory.Exists(profile))
            {
                MessageBox.Show(this, "浏览器 profile 还不存在。先在主会话运行 `cua session edge --sign-in` 登录。",
                    "cua · 浏览器", MessageBoxButtons.OK, MessageBoxIcon.Information);
                return;
            }
            string lockfile = Json.Str(d, "lockfile");
            if (HolderCount(d) > 0 || (lockfile != null && lockfile != "absent" && lockfile != "stale"))
            {
                MessageBox.Show(this, "浏览器 profile 正在被使用（" + EdgeStateText(d) +
                    "）。\n先关闭所有使用它的浏览器窗口再备份。",
                    "cua · 浏览器", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                return;
            }
            if (!Warn("备份会复制该 profile 的 cookie 和已保存密码，仍然保存在本机同一用户目录。\n\n继续备份？"))
                return;
            string dest = profile + "-backup-" + DateTime.Now.ToString("yyyyMMdd-HHmmss");
            Cursor previous = Cursor;
            try
            {
                Cursor = Cursors.WaitCursor;
                CopyDirectory(profile, dest);
                MessageBox.Show(this, "已备份到：\n" + dest,
                    "cua · 浏览器", MessageBoxButtons.OK, MessageBoxIcon.Information);
            }
            catch (Exception ex)
            {
                MessageBox.Show(this, "备份失败：\n" + ex.GetBaseException().Message,
                    "cua · 浏览器", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
            finally
            {
                Cursor = previous;
            }
        }

        internal void DeleteEdgeProfileFromSettings()
        {
            if (!Warn("删除浏览器 profile 会删除其中的 cookie 和已保存密码，无法撤销。\n" +
                      "子会话之后需要重新登录。\n\n确定删除？"))
                return;
            var d = MergedEdgeStatus();
            string lockfile = Json.Str(d, "lockfile");
            if (HolderCount(d) > 0 || (lockfile != null && lockfile != "absent" && lockfile != "stale"))
            {
                MessageBox.Show(this, "浏览器 profile 正在被使用（" + EdgeStateText(d) +
                    "）。\n先关闭所有使用它的浏览器窗口再删除。",
                    "cua · 浏览器", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                return;
            }
            var r = RunCua("session edge --delete-profile --confirm", 30000);
            if (r.ExitCode == 0)
            {
                MessageBox.Show(this, CuaDetail(r),
                    "cua · 浏览器", MessageBoxButtons.OK, MessageBoxIcon.Information);
            }
            else
            {
                MessageBox.Show(this, "删除失败：\n\n" + CuaDetail(r),
                    "cua · 浏览器", MessageBoxButtons.OK, MessageBoxIcon.Warning);
            }
        }

        private static void CopyDirectory(string source, string dest)
        {
            Directory.CreateDirectory(dest);
            foreach (string file in Directory.GetFiles(source))
                File.Copy(file, Path.Combine(dest, Path.GetFileName(file)), true);
            foreach (string dir in Directory.GetDirectories(source))
            {
                if ((File.GetAttributes(dir) & FileAttributes.ReparsePoint) != 0) continue;
                CopyDirectory(dir, Path.Combine(dest, Path.GetFileName(dir)));
            }
        }

        private CuaResult RunCua(string arguments, int timeoutMs)
        {
            var result = new CuaResult();
            try
            {
                var psi = new ProcessStartInfo(_opt.CuaExe, arguments)
                {
                    UseShellExecute = false,
                    CreateNoWindow = true,
                    RedirectStandardOutput = true,
                    RedirectStandardError = true,
                    WorkingDirectory = Path.GetDirectoryName(_opt.CuaExe) ?? _opt.DataDir
                };
                psi.EnvironmentVariables["CUA_DATA_DIR"] = _opt.DataDir;
                using (var p = new Process { StartInfo = psi })
                {
                    p.Start();
                    Task<string> stdout = p.StandardOutput.ReadToEndAsync();
                    Task<string> stderr = p.StandardError.ReadToEndAsync();
                    if (!p.WaitForExit(timeoutMs))
                    {
                        try { p.Kill(); } catch { }
                        result.ExitCode = -1;
                        result.Stderr = "cua " + arguments + " timed out after " + timeoutMs + " ms";
                    }
                    else
                    {
                        result.ExitCode = p.ExitCode;
                    }
                    try { Task.WaitAll(new Task[] { stdout, stderr }, 3000); } catch { }
                    result.Stdout = stdout.Status == TaskStatus.RanToCompletion ? stdout.Result : "";
                    result.Stderr = stderr.Status == TaskStatus.RanToCompletion ? stderr.Result : result.Stderr ?? "";
                }
            }
            catch (Exception ex)
            {
                result.ExitCode = -1;
                result.Stderr = ex.GetBaseException().Message;
            }
            return result;
        }

        private static string CuaDetail(CuaResult r)
        {
            string text = null;
            try
            {
                var d = Json.Parse(r.Stdout);
                text = Json.Str(d, "detail");
                string status = Json.Str(d, "status");
                string code = Json.Str(d, "code");
                if (string.IsNullOrEmpty(text) && !string.IsNullOrEmpty(status))
                    text = "status: " + status;
                if (!string.IsNullOrEmpty(code))
                    text = (text ?? "") + " (" + code + ")";
            }
            catch { }
            if (string.IsNullOrEmpty(text))
                text = string.IsNullOrWhiteSpace(r.Stderr) ? r.Stdout : r.Stderr;
            if (string.IsNullOrWhiteSpace(text))
                text = "exit code " + r.ExitCode;
            text = text.Trim();
            return text.Length > 1600 ? text.Substring(0, 1600) + "…" : text;
        }

        private sealed class CuaResult
        {
            internal int ExitCode;
            internal string Stdout = "";
            internal string Stderr = "";
        }

        private void OpenSettings()
        {
            if (!Visible) ShowViewer(!_viewOnly);
            using (var form = new SessionSettingsForm(this))
                form.ShowDialog(this);
        }

        internal void TakeOverFromSettings()
        {
            ShowViewer(false);
        }

        internal void ReleaseFromSettings()
        {
            ShowViewer(true);
        }

        internal bool StartFromSettings()
        {
            if (SessionConnected) return false;
            _statusPill.SetState("正在启动子会话", Theme.Accent);
            Connect(false);
            return true;
        }

        internal bool LogoffFromSettings()
        {
            if (!SessionConnected) return false;
            if (!Warn("注销子会话会关闭其中的所有应用（包括哔哩哔哩、文档等）。观察窗和托盘图标会保留，之后可以再启动。\n\n确定注销？"))
                return false;
            LogoffSession();
            return true;
        }

        internal bool RestartFromSettings()
        {
            if (!SessionConnected) return StartFromSettings();
            if (!Warn("重新启动会先注销当前子会话，关闭其中的所有应用，然后创建一个新的子会话。\n\n确定继续？"))
                return false;
            LogoffSession();
            var timer = new System.Windows.Forms.Timer { Interval = 800 };
            timer.Tick += delegate
            {
                timer.Stop();
                timer.Dispose();
                Connect(false);
            };
            timer.Start();
            return true;
        }

        internal bool ExitFromSettings()
        {
            if (!Warn("注销并退出观察器会关闭子会话中的所有应用，并移除托盘图标。\n\n确定继续？"))
                return false;
            StopSession();
            return true;
        }

        internal void OpenCredentialsFromSettings()
        {
            using (var dialog = new CredentialDialog())
            {
                if (dialog.ShowDialog(this) != DialogResult.OK) return;
                try { _credential = CredentialStore.Load(); }
                catch (Exception ex) { SetError("saved credential is unreadable: " + ex.GetBaseException().Message); }
                UpdateMeta();
                WriteState();
            }
        }

        internal void HideViewerFromSettings()
        {
            HideViewer();
        }

        private bool Warn(string message)
        {
            return MessageBox.Show(this, message, "cua 子会话",
                       MessageBoxButtons.YesNo, MessageBoxIcon.Warning,
                       MessageBoxDefaultButton.Button2) == DialogResult.Yes;
        }

        private void LogoffSession()
        {
            try { _poll.Stop(); } catch { }
            try { _rdp.Disconnect(); } catch { }
            try
            {
                if (_childId.HasValue)
                {
                    if (_foreignChild || _ownedChildId != _childId)
                        SetError("已跳过注销：子会话 " + _childId.Value + " 不是本进程创建的");
                    else
                        ChildSessionApi.Logoff(_childId.Value);
                }
            }
            catch (Exception ex)
            {
                SetError("log off failed: " + ex.GetBaseException().Message);
            }

            _connected = false;
            _childId = null;
            _agentPipe = null;
            _agentReady = false;
            _agentTried = false;
            _agentAttempts = 0;
            _agentRetryAt = DateTime.MinValue;
            _viewerInitialized = true;
            _readyStatus = false;
            _lastError = null;
            ReleaseStartupQuarantine();
            _startup = null;
            _startupReleased = true;
            _startupReleaseAt = DateTime.MinValue;
            _statusPill.SetState("子会话已注销", Theme.Warn);
            UpdateMeta();
            UpdateButtons();
            WriteState();
        }

        private void OnFormClosing(object sender, FormClosingEventArgs e)
        {
            if (_powerRequested)
            {
                Native.SetThreadExecutionState(Native.ES_CONTINUOUS);
                _powerRequested = false;
            }
            if (_stopping) return;
            // Closing the viewer must never kill the child session. Use the
            // settings menu or `cua session stop` to log it off.
            e.Cancel = true;
            HideViewer();
        }

        public string HandleHostCommand(Dictionary<string, object> request)
        {
            if (InvokeRequired)
            {
                return (string)Invoke(new Func<Dictionary<string, object>, string>(HandleHostCommand), request);
            }
            string op = Json.Str(request, "op") ?? "status";
            try
            {
                switch (op)
                {
                    case "ping":
                        break;
                    case "status":
                        break;
                    case "view":
                        ShowViewer(Json.Bool(request, "view_only", true));
                        break;
                    case "hide":
                        HideViewer();
                        break;
                    case "takeover":
                        ShowViewer(false);
                        break;
                    case "release":
                        ShowViewer(true);
                        break;
                    case "vnc.child":
                        SwitchViewMode(true);
                        break;
                    case "stop":
                        {
                            string response = Json.Serialize(Status());
                            BeginInvoke(new Action(StopSession));
                            return response;
                        }
                    default:
                        return Json.Serialize(new Dictionary<string, object>
                        {
                            { "ok", false },
                            { "error", "unknown op: " + op }
                        });
                }
                return Json.Serialize(Status());
            }
            catch (Exception ex)
            {
                return Json.Serialize(new Dictionary<string, object>
                {
                    { "ok", false },
                    { "error", ex.GetBaseException().Message }
                });
            }
        }

        private Dictionary<string, object> Status()
        {
            return new Dictionary<string, object>
            {
                { "ok", true },
                { "schema", "cua-session-status-v1" },
                { "host_pid", Process.GetCurrentProcess().Id },
                { "child_session_id", _childId.HasValue ? (object)_childId.Value : 0 },
                { "agent_pipe", _agentPipe ?? "" },
                { "agent_ready", _agentReady },
                { "connected", _connected },
                { "viewer_visible", Visible && WindowState != FormWindowState.Minimized },
                { "viewer_shown", _viewerShown },
                { "viewer_maximized", _isMaximized },
                { "viewer_x", Bounds.X },
                { "viewer_y", Bounds.Y },
                { "viewer_width", Bounds.Width },
                { "viewer_height", Bounds.Height },
                { "view_only", _viewOnly },
                { "width", _opt.Width },
                { "height", _opt.Height },
                { "scale", _scalePercent },
                { "cursor", _opt.Cursor },
                { "cursor_pipe", _cursorPipeName ?? "" },
                { "cursor_overlay", _cursor != null && _cursor.IsAlive },
                { "cursor_visible", _cursor != null && _cursor.IsShown },
                { "cursor_idle_ms", _cursor != null ? _cursor.IdleAgeMs : 0 },
                { "cursor_events", _cursorEvents },
                { "glow_ticks", _glowTicks },
                { "glow_err", _glowError },
                { "glow_alive", _glow != null && _glow.IsAlive },
                { "credential_saved", _credential != null },
                { "credential_user", _credential != null ? _credential.UserName : "" },
                { "startup_quarantined", _startup != null && !_startupReleased },
                { "keep_startup", _opt.KeepStartup },
                { "preserved_session", _opt.KeepChildSession },
                { "child_owned", !_foreignChild && _ownedChildId.HasValue },
                { "power_request", _powerRequested },
                { "reconnect", new Dictionary<string, object> {
                    { "attempts", _reconnectAttempts },
                    { "plain_tried", _plainTried },
                    { "at", _reconnectAt == DateTime.MinValue ? "" : _reconnectAt.ToString("o") }
                } },
                { "started", _started.ToString("o") },
                { "last_error", _lastError ?? "" }
            };
        }

        private void WriteState()
        {
            try
            {
                var state = Status();
                state["schema"] = "cua-session-v1";
                state["host_pipe"] = _opt.HostPipe;
                state["cua_exe"] = _opt.CuaExe;
                state["data_dir"] = _opt.DataDir;
                state["child_owned"] = !_foreignChild && _ownedChildId.HasValue;
                File.WriteAllText(Path.Combine(_opt.DataDir, "session.json"), Json.Serialize(state));
                if (string.IsNullOrEmpty(_lastError))
                {
                    string err = Path.Combine(_opt.DataDir, "session-error.json");
                    if (File.Exists(err)) File.Delete(err);
                }
            }
            catch { }
        }

        private void SetError(string message)
        {
            _lastError = message;
            _statusPill.SetState("错误", Theme.Warn);
            try
            {
                File.WriteAllText(Path.Combine(_opt.DataDir, "session-error.json"),
                    Json.Serialize(new Dictionary<string, object>
                    {
                        { "ok", false },
                        { "kind", "session" },
                        { "error", message }
                    }));
            }
            catch { }
        }

        private void Fail(string message)
        {
            SetError(message);
            WriteState();
            if (_opt.View)
                MessageBox.Show(message, "cua child session", MessageBoxButtons.OK, MessageBoxIcon.Error);
            BeginInvoke(new Action(StopSession));
        }

        private void DisposeTray()
        {
            if (_tray == null) return;
            try { _tray.Visible = false; } catch { }
            try { _tray.Dispose(); } catch { }
            _tray = null;
            try { _trayMenu?.Dispose(); } catch { }
            _trayMenu = null;
            try { _tips?.Dispose(); } catch { }
            _tips = null;
        }

        private void StopSession()
        {
            if (_stopping) return;
            _stopping = true;
            try { _poll.Stop(); } catch { }
            try { _rdp.Disconnect(); } catch { }
            try
            {
                // Same ownership rule as LogoffSession: never tear down a session
                // another program created.
                if (_childId.HasValue && !_foreignChild && _ownedChildId == _childId)
                    ChildSessionApi.Logoff(_childId.Value);
            }
            catch { }
            try
            {
                string state = Path.Combine(_opt.DataDir, "session.json");
                if (File.Exists(state)) File.Delete(state);
            }
            catch { }
            try { _pipe.Stop(); } catch { }
            StopCursor();
            ReleaseStartupQuarantine();
            DisposeTray();
            Close();
            Application.Exit();
        }
    }
}
