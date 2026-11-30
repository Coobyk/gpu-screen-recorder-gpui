using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace GsrWinUI.Controls;

public sealed partial class SecretEditBox : UserControl
{
    public static readonly DependencyProperty ValueProperty = DependencyProperty.Register(
        nameof(Value),
        typeof(string),
        typeof(SecretEditBox),
        new PropertyMetadata(string.Empty, OnValueChanged));

    private bool _updating;

    public SecretEditBox()
    {
        InitializeComponent();
    }

    public string Value
    {
        get => (string)(GetValue(ValueProperty) ?? string.Empty);
        set => SetValue(ValueProperty, value ?? string.Empty);
    }

    private static void OnValueChanged(DependencyObject dependencyObject, DependencyPropertyChangedEventArgs args)
    {
        var control = (SecretEditBox)dependencyObject;
        control.SyncText((string?)args.NewValue ?? string.Empty);
    }

    private void SyncText(string value)
    {
        if (_updating)
        {
            return;
        }

        _updating = true;
        try
        {
            if (MaskedBox.Password != value)
            {
                MaskedBox.Password = value;
            }

            if (VisibleBox.Text != value)
            {
                VisibleBox.Text = value;
            }
        }
        finally
        {
            _updating = false;
        }
    }

    private void MaskedBox_PasswordChanged(object sender, RoutedEventArgs e)
    {
        if (_updating)
        {
            return;
        }

        _updating = true;
        try
        {
            Value = MaskedBox.Password;
            if (VisibleBox.Text != MaskedBox.Password)
            {
                VisibleBox.Text = MaskedBox.Password;
            }
        }
        finally
        {
            _updating = false;
        }
    }

    private void VisibleBox_TextChanged(object sender, TextChangedEventArgs e)
    {
        if (_updating)
        {
            return;
        }

        _updating = true;
        try
        {
            Value = VisibleBox.Text;
            if (MaskedBox.Password != VisibleBox.Text)
            {
                MaskedBox.Password = VisibleBox.Text;
            }
        }
        finally
        {
            _updating = false;
        }
    }

    private void RevealButton_Checked(object sender, RoutedEventArgs e)
    {
        MaskedBox.Visibility = Visibility.Collapsed;
        VisibleBox.Visibility = Visibility.Visible;
        RevealButton.Content = "Hide";
    }

    private void RevealButton_Unchecked(object sender, RoutedEventArgs e)
    {
        VisibleBox.Visibility = Visibility.Collapsed;
        MaskedBox.Visibility = Visibility.Visible;
        RevealButton.Content = "Show";
    }
}
