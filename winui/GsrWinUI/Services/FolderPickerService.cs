using Microsoft.UI.Xaml;
using Windows.Storage.Pickers;

namespace GsrWinUI.Services;

public sealed class FolderPickerService
{
    private readonly Window _window;

    public FolderPickerService(Window window)
    {
        _window = window;
    }

    public async Task<string?> PickFolderAsync()
    {
        var picker = new FolderPicker
        {
            SuggestedStartLocation = PickerLocationId.VideosLibrary,
        };
        picker.FileTypeFilter.Add("*");

        var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(_window);
        WinRT.Interop.InitializeWithWindow.Initialize(picker, hwnd);
        var folder = await picker.PickSingleFolderAsync();
        return folder?.Path;
    }
}
