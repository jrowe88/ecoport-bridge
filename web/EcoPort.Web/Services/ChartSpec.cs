namespace EcoPort.Web.Services;

/// <summary>
/// A time-axis chart as the dashboard describes it, independent of the charting library.
/// <c>wwwroot/js/charts.js</c> turns it into an Apache ECharts option. One y-axis per chart:
/// two measures of different scale go in two charts.
/// </summary>
/// <param name="Unit">Shown after values on the axis and in the tooltip, e.g. <c>W</c>.</param>
/// <param name="Decimals">Decimals in the tooltip.</param>
/// <param name="YSoftMax">The y-axis reaches at least this high, so an all-zero series still has a sensible scale.</param>
/// <param name="XFormat"><c>time</c> (hours and minutes) or <c>date</c> (day labels).</param>
public sealed record ChartSpec(
    string Unit,
    IReadOnlyList<ChartSeriesSpec> Series,
    long XMin,
    long XMax,
    string XFormat = "time",
    int Decimals = 0,
    double? YMin = 0,
    double? YMax = null,
    double? YSoftMax = null,
    IReadOnlyList<ChartBand>? Bands = null,
    IReadOnlyList<ChartMarker>? Markers = null);

/// <param name="Kind"><c>line</c> or <c>bar</c>.</param>
/// <param name="Slot">Categorical color slot, 1-based (1 blue, 2 orange, …); fixed per measure, never by rank.</param>
/// <param name="Step">Draw a line as steps: the value holds until the next point.</param>
/// <param name="Stack">Bars with the same stack name sit on top of each other.</param>
/// <param name="Faded">Draw lighter, for partial-data bars; the legend says what it means.</param>
/// <param name="Points">Unix ms and value; a null value breaks the line (a gap in the data).</param>
public sealed record ChartSeriesSpec(
    string Name,
    string Kind,
    int Slot,
    IReadOnlyList<ChartPoint> Points,
    bool Step = false,
    string? Stack = null,
    bool Faded = false);

/// <param name="Note">Extra tooltip text for this point, e.g. the energy take behind a percentage.</param>
public readonly record struct ChartPoint(long T, double? V, string? Note = null);

/// <summary>A shaded stretch of the x-axis, e.g. the heater running.</summary>
public sealed record ChartBand(long From, long To);

/// <summary>A labelled vertical line, e.g. a boot. <paramref name="Severity"/>: <c>info</c> or <c>warning</c>.</summary>
public sealed record ChartMarker(long T, string Label, string Severity = "info");
