using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Data;

namespace GsrWinUI.Converters;

public sealed class BoolToVisibilityConverter : IValueConverter
{
    public object Convert(object value, Type targetType, object parameter, string language)
    {
        var visible = value is bool boolean && boolean;
        if (parameter is string text && text.Equals("Inverse", StringComparison.OrdinalIgnoreCase))
        {
            visible = !visible;
        }

        return visible ? Visibility.Visible : Visibility.Collapsed;
    }

    public object ConvertBack(object value, Type targetType, object parameter, string language)
    {
        var boolean = value is Visibility visibility && visibility == Visibility.Visible;
        if (parameter is string text && text.Equals("Inverse", StringComparison.OrdinalIgnoreCase))
        {
            boolean = !boolean;
        }

        return boolean;
    }
}

public sealed class InverseBooleanConverter : IValueConverter
{
    public object Convert(object value, Type targetType, object parameter, string language)
    {
        return value is bool boolean ? !boolean : true;
    }

    public object ConvertBack(object value, Type targetType, object parameter, string language)
    {
        return value is bool boolean ? !boolean : false;
    }
}

public sealed class StringEqualityVisibilityConverter : IValueConverter
{
    public object Convert(object value, Type targetType, object parameter, string language)
    {
        var expected = parameter?.ToString() ?? string.Empty;
        var actual = value?.ToString() ?? string.Empty;
        return string.Equals(actual, expected, StringComparison.OrdinalIgnoreCase)
            ? Visibility.Visible
            : Visibility.Collapsed;
    }

    public object ConvertBack(object value, Type targetType, object parameter, string language)
    {
        throw new NotSupportedException();
    }
}

public sealed class StringEqualityInverseVisibilityConverter : IValueConverter
{
    public object Convert(object value, Type targetType, object parameter, string language)
    {
        var expected = parameter?.ToString() ?? string.Empty;
        var actual = value?.ToString() ?? string.Empty;
        return string.Equals(actual, expected, StringComparison.OrdinalIgnoreCase)
            ? Visibility.Collapsed
            : Visibility.Visible;
    }

    public object ConvertBack(object value, Type targetType, object parameter, string language)
    {
        throw new NotSupportedException();
    }
}
