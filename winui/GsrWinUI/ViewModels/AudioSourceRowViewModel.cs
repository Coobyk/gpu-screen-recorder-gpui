using System.Collections.ObjectModel;
using System.Windows.Input;
using GsrWinUI.Models;

namespace GsrWinUI.ViewModels;

public enum AudioSourceInputKind
{
    Device,
    Application,
    CustomApplication,
}

public sealed class AudioSourceRowViewModel : ObservableObject
{
    private string _kind;
    private AudioDeviceInfo? _selectedDevice;
    private string? _selectedApplication;
    private string _customApplication = string.Empty;

    public AudioSourceRowViewModel(
        string kind,
        ObservableCollection<AudioDeviceInfo> availableDevices,
        ObservableCollection<string> availableApplications,
        ICommand removeCommand)
    {
        _kind = kind;
        AvailableDevices = availableDevices;
        AvailableApplications = availableApplications;
        RemoveCommand = removeCommand;
    }

    public ObservableCollection<AudioDeviceInfo> AvailableDevices { get; }
    public ObservableCollection<string> AvailableApplications { get; }
    public ICommand RemoveCommand { get; }

    public string Kind
    {
        get => _kind;
        set
        {
            if (SetProperty(ref _kind, value))
            {
                OnPropertyChanged(nameof(IsDevice));
                OnPropertyChanged(nameof(IsApplication));
                OnPropertyChanged(nameof(IsCustomApplication));
            }
        }
    }

    public bool IsDevice => Kind == nameof(AudioSourceInputKind.Device);
    public bool IsApplication => Kind == nameof(AudioSourceInputKind.Application);
    public bool IsCustomApplication => Kind == nameof(AudioSourceInputKind.CustomApplication);

    public AudioDeviceInfo? SelectedDevice
    {
        get => _selectedDevice;
        set => SetProperty(ref _selectedDevice, value);
    }

    public string? SelectedApplication
    {
        get => _selectedApplication;
        set => SetProperty(ref _selectedApplication, value);
    }

    public string CustomApplication
    {
        get => _customApplication;
        set => SetProperty(ref _customApplication, value);
    }

    public (AudioSourceInputKind Kind, string Name)? ToInput()
    {
        if (IsDevice)
        {
            return SelectedDevice is null || string.IsNullOrWhiteSpace(SelectedDevice.Id)
                ? null
                : (AudioSourceInputKind.Device, SelectedDevice.Id);
        }

        if (IsApplication)
        {
            return string.IsNullOrWhiteSpace(SelectedApplication)
                ? null
                : (AudioSourceInputKind.Application, SelectedApplication!);
        }

        return string.IsNullOrWhiteSpace(CustomApplication)
            ? null
            : (AudioSourceInputKind.CustomApplication, CustomApplication.Trim());
    }

    public string? ToConfigValue()
    {
        var input = ToInput();
        if (input is null)
        {
            return null;
        }

        return input.Value.Kind == AudioSourceInputKind.Device
            ? $"device:{input.Value.Name}"
            : $"app:{input.Value.Name}";
    }
}
