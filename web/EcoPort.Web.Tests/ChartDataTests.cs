using EcoPort.Cloud.Contracts;
using EcoPort.Web.Services;

namespace EcoPort.Web.Tests;

public sealed class ChartDataTests
{
    private static readonly DateTimeOffset T0 = new(2026, 11, 20, 12, 0, 0, TimeSpan.Zero);

    private static TelemetryPointDto P(double minutes, int watts, int opState = 1) =>
        new(T0.AddMinutes(minutes), opState, watts, 50.0, 6000);

    private static HourlyRollupDto H(DateTimeOffset hourStart, double energyWh = 100, double heatingSeconds = 1800, double covered = 3600) => new(
        hourStart, 240, covered, energyWh, heatingSeconds, energyWh, 300, 70, 70, 70, 3000,
        12, -40, -42, 2, 200_000, 0, 0, 0, false);

    [Fact]
    public void WithGaps_InsertsNullAfterLongSpacing()
    {
        var points = ChartData.WithGaps([P(0, 1), P(1, 2), P(30, 3)], p => p.T, p => p.ElectricityRateW, TimeSpan.FromMinutes(5));

        Assert.Equal([1d, 2d, null, 3d], points.Select(p => p.V));
        Assert.Equal(ChartData.Ms(T0.AddMinutes(1)) + 1, points[2].T);
    }

    [Fact]
    public void GapThreshold_IsThreeTimesMedianSpacing_AtLeastFiveMinutes()
    {
        var fifteenSeconds = Enumerable.Range(0, 10).Select(i => T0.AddSeconds(15 * i)).ToList();
        var threeMinutes = Enumerable.Range(0, 10).Select(i => T0.AddMinutes(3 * i)).ToList();

        Assert.Equal(TimeSpan.FromMinutes(5), ChartData.GapThreshold(fifteenSeconds));
        Assert.Equal(TimeSpan.FromMinutes(9), ChartData.GapThreshold(threeMinutes));
    }

    [Fact]
    public void HeatingRuns_HoldUntilNextSample_AndStopAtGaps()
    {
        var points = new[]
        {
            P(0, 0, 0), P(1, 286), P(2, 286), P(3, 0, 0), // run 1: 1 → 3
            P(4, 286), P(5, 286),                         // run 2: 4 → 5, then a gap
            P(60, 286),                                   // lone point after the gap: zero length, dropped
        };

        var bands = ChartData.HeatingRuns(points, TimeSpan.FromMinutes(5));

        Assert.Equal(
            [new ChartBand(ChartData.Ms(T0.AddMinutes(1)), ChartData.Ms(T0.AddMinutes(3))),
             new ChartBand(ChartData.Ms(T0.AddMinutes(4)), ChartData.Ms(T0.AddMinutes(5)))],
            bands);
    }

    [Fact]
    public void Markers_KeepBootsAndLinkEvents_NotStateChanges()
    {
        var events = new[]
        {
            new DeviceEventDto(T0, "boot", "b", null),
            new DeviceEventDto(T0.AddMinutes(1), "opStateChanged", "b", null),
            new DeviceEventDto(T0.AddMinutes(2), "heaterLinkLost", "b", null),
            new DeviceEventDto(T0.AddDays(-5), "boot", "a", null),
        };

        var markers = ChartData.Markers(events, T0.AddHours(-1), T0.AddHours(1));

        // Two minutes apart in a two-hour range: within 1/40 of it, so one merged marker.
        var marker = Assert.Single(markers);
        Assert.Equal("!B×2", marker.Label);
        Assert.Equal("warning", marker.Severity);
    }

    [Fact]
    public void Markers_FarApart_StaySeparate()
    {
        var events = new[] { new DeviceEventDto(T0, "boot", "b", null), new DeviceEventDto(T0.AddHours(12), "heaterLinkLost", "b", null) };

        var markers = ChartData.Markers(events, T0.AddHours(-12), T0.AddHours(12));

        Assert.Equal(["B", "!"], markers.Select(m => m.Label));
        Assert.Equal(["info", "warning"], markers.Select(m => m.Severity));
    }

    [Fact]
    public void DailyTotals_GroupByLocalDay_AndFillEmptyDays()
    {
        var zone = TimeZoneInfo.CreateCustomTimeZone("UTC-6", TimeSpan.FromHours(-6), "UTC-6", "UTC-6");
        // 03:00 UTC on 21 Nov is 21:00 on 20 Nov local.
        var hours = new[] { H(new(2026, 11, 21, 3, 0, 0, TimeSpan.Zero)), H(new(2026, 11, 21, 7, 0, 0, TimeSpan.Zero)) };

        var days = ChartData.DailyTotals(hours, zone, new DateOnly(2026, 11, 21), 3);

        Assert.Equal([new DateOnly(2026, 11, 19), new DateOnly(2026, 11, 20), new DateOnly(2026, 11, 21)], days.Select(d => d.Day));
        Assert.Equal([0, 0.1, 0.1], days.Select(d => Math.Round(d.Kwh, 3)));
        Assert.Equal(0.5, days[1].HeatingHours, 6);
        Assert.Equal(1 / 24.0, days[1].Coverage, 6);
        Assert.True(days[1].Partial);
        Assert.Equal(0, days[0].Coverage);
    }

    [Fact]
    public void DailyTotals_FullDay_IsNotPartial()
    {
        var day = new DateOnly(2026, 11, 20);
        var hours = Enumerable.Range(0, 24).Select(h => H(new DateTimeOffset(2026, 11, 20, h, 0, 0, TimeSpan.Zero)));

        var total = Assert.Single(ChartData.DailyTotals(hours, TimeZoneInfo.Utc, day, 1));

        Assert.Equal(2.4, total.Kwh, 6);
        Assert.Equal(1, total.Coverage, 6);
        Assert.False(total.Partial);
    }

    [Fact]
    public void DailyEnergy_SplitsPartialDaysIntoAFadedSeries()
    {
        var days = new[]
        {
            new DayTotal(new DateOnly(2026, 11, 20), 2.5, 6, 1),
            new DayTotal(new DateOnly(2026, 11, 21), 0.4, 1, 0.3),
            new DayTotal(new DateOnly(2026, 11, 22), 0, 0, 0),
        };

        var spec = ChartData.DailyEnergy(days, TimeZoneInfo.Utc);

        Assert.Equal([2.5, null, null], spec.Series[0].Points.Select(p => p.V));
        Assert.Equal([null, 0.4, null], spec.Series[1].Points.Select(p => p.V));
        Assert.True(spec.Series[1].Faded);
        Assert.Equal("date", spec.XFormat);
    }

    [Fact]
    public void Power_IsAStepLine_WithHeatingBands()
    {
        var spec = ChartData.Power([P(0, 286), P(1, 286), P(2, 0, 0)], [], T0.AddHours(-24), T0.AddMinutes(5));

        var series = Assert.Single(spec.Series);
        Assert.True(series.Step);
        Assert.Equal("W", spec.Unit);
        Assert.Single(spec.Bands!);
    }
}
