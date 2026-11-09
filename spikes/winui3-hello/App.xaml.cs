using System;
using System.Diagnostics;
using Microsoft.UI.Composition.SystemBackdrops;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;

namespace WinUiHello;

public partial class App : Application
{
    private Window? _window;

    public App() => InitializeComponent();

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        var grid = new Grid { Padding = new Thickness(14, 0, 14, 0) };
        grid.Children.Add(new TextBlock { Text = "WiMac", VerticalAlignment = VerticalAlignment.Center });
        grid.Children.Add(new TextBlock { Text = DateTime.Now.ToString("HH:mm"), HorizontalAlignment = HorizontalAlignment.Right, VerticalAlignment = VerticalAlignment.Center });
        _window = new Window { Content = grid, SystemBackdrop = new DesktopAcrylicBackdrop() };
        var aw = _window.AppWindow;
        if (aw.Presenter is OverlappedPresenter p) { p.SetBorderAndTitleBar(false, false); p.IsResizable = false; }
        aw.IsShownInSwitchers = false;
        aw.MoveAndResize(new Windows.Graphics.RectInt32(0, 0, 2560, 35));
        _window.Activate();
        Console.Error.WriteLine($"winui3: first activate at {(DateTime.Now - Process.GetCurrentProcess().StartTime).TotalMilliseconds:F1} ms");
        var secs = Environment.GetCommandLineArgs();
        for (int i = 0; i < secs.Length - 1; i++)
            if (secs[i] == "--exit-after-secs" && int.TryParse(secs[i + 1], out var s))
            {
                var t = Microsoft.UI.Dispatching.DispatcherQueue.GetForCurrentThread().CreateTimer();
                t.Interval = TimeSpan.FromSeconds(s); t.IsRepeating = false;
                t.Tick += (_, _) => Exit(); t.Start();
            }
    }
}
