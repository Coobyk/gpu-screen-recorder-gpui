using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Navigation;
using GsrWinUI.ViewModels;

namespace GsrWinUI.Pages;

public sealed partial class CaptureSettingsPage : Page
{
    public CaptureSettingsPage()
    {
        InitializeComponent();
    }

    protected override void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        DataContext = e.Parameter as MainViewModel;
    }
}
