using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Navigation;
using GsrWinUI.Pages;
using GsrWinUI.ViewModels;

namespace GsrWinUI;

public sealed partial class MainPage : Page
{
    private MainViewModel? _viewModel;

    public MainPage()
    {
        InitializeComponent();
    }

    protected override void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        _viewModel = e.Parameter as MainViewModel;
        NavigateTo("capture");
    }

    private void RootNavigationView_Loaded(object sender, Microsoft.UI.Xaml.RoutedEventArgs e)
    {
        if (RootNavigationView.SelectedItem is null && RootNavigationView.MenuItems.Count > 0)
        {
            RootNavigationView.SelectedItem = RootNavigationView.MenuItems[0];
        }
    }

    private void RootNavigationView_SelectionChanged(NavigationView sender, NavigationViewSelectionChangedEventArgs args)
    {
        if (args.SelectedItem is NavigationViewItem item)
        {
            NavigateTo(item.Tag?.ToString() ?? "capture");
        }
    }

    private void NavigateTo(string tag)
    {
        if (_viewModel is null)
        {
            return;
        }

        var pageType = tag switch
        {
            "record" => typeof(RecordPage),
            "replay" => typeof(ReplayPage),
            "stream" => typeof(StreamPage),
            _ => typeof(CaptureSettingsPage),
        };

        _viewModel.SelectedPage = tag;
        if (ContentFrame.CurrentSourcePageType != pageType)
        {
            ContentFrame.Navigate(pageType, _viewModel);
        }
    }
}
