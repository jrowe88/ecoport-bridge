using System.Globalization;
using EcoPort.Cloud.Contracts;

namespace EcoPort.Web.Services;

/// <summary>Energy and heating for one local calendar day, summed from hourly rollups.</summary>
/// <param name="Coverage">Share of the day's 24 hours that has data, 0–1.</param>
public sealed record DayTotal(DateOnly Day, double Kwh, double HeatingHours, double Coverage)
{
    /// <summary>Below this coverage a day's totals are shown as partial.</summary>
    public const double FullDay = 0.9;

    public bool Partial => Coverage < FullDay;
}

/// <summary>Builds <see cref="ChartSpec"/>s from API data. Pure functions, so they are unit-tested directly.</summary>
public static class ChartData
{
    /// <summary>Categorical slots (see <c>charts.js</c>): blue for the main measure, orange for heating.</summary>
    public const int Blue = 1;
    public const int Orange = 2;

    /// <summary>Hourly points are further apart than this only when hours are missing.</summary>
    private static readonly TimeSpan HourlyGap = TimeSpan.FromMinutes(90);

    public static long Ms(DateTimeOffset t) => t.ToUnixTimeMilliseconds();

    /// <summary>
    /// The largest spacing that still counts as continuous data: 3× the median spacing, at least
    /// 5 minutes (raw samples are 15 s apart; the API buckets a day into ~3-minute points).
    /// </summary>
    public static TimeSpan GapThreshold(IReadOnlyList<DateTimeOffset> times)
    {
        if (times.Count < 3)
        {
            return TimeSpan.FromMinutes(5);
        }

        var spacings = times.Zip(times.Skip(1), (a, b) => (b - a).Ticks).Order().ToList();
        var median = TimeSpan.FromTicks(spacings[spacings.Count / 2]);
        return median * 3 > TimeSpan.FromMinutes(5) ? median * 3 : TimeSpan.FromMinutes(5);
    }

    /// <summary>Points in time order, with a null point after any spacing over <paramref name="maxGap"/> so the line breaks there.</summary>
    public static IReadOnlyList<ChartPoint> WithGaps<T>(
        IEnumerable<T> items, Func<T, DateTimeOffset> time, Func<T, double?> value, TimeSpan maxGap, Func<T, string?>? note = null)
    {
        var result = new List<ChartPoint>();
        DateTimeOffset? previous = null;
        foreach (var item in items.OrderBy(time))
        {
            var t = time(item);
            if (previous is { } p && t - p > maxGap)
            {
                result.Add(new ChartPoint(Ms(p) + 1, null));
            }

            result.Add(new ChartPoint(Ms(t), value(item), note?.Invoke(item)));
            previous = t;
        }

        return result;
    }

    /// <summary>
    /// Stretches where the heater was running (op state 1). A run lasts until the next point, or
    /// ends at its last point when a gap follows, so missing data is never shaded.
    /// </summary>
    public static IReadOnlyList<ChartBand> HeatingRuns(IReadOnlyList<TelemetryPointDto> points, TimeSpan maxGap)
    {
        var bands = new List<ChartBand>();
        var sorted = points.OrderBy(p => p.T).ToList();
        DateTimeOffset? start = null;
        for (var i = 0; i < sorted.Count; i++)
        {
            if (sorted[i].OpState != 1)
            {
                continue;
            }

            start ??= sorted[i].T;
            var next = i + 1 < sorted.Count ? sorted[i + 1] : null;
            var nextIsContinuous = next is not null && next.T - sorted[i].T <= maxGap;
            if (nextIsContinuous && next!.OpState == 1)
            {
                continue; // the run goes on
            }

            // Running holds until the next sample; before a gap (or at the end) stop at this one.
            var end = nextIsContinuous ? next!.T : sorted[i].T;
            if (end > start.Value)
            {
                bands.Add(new ChartBand(Ms(start.Value), Ms(end)));
            }

            start = null;
        }

        return bands;
    }

    /// <summary>Marker glyph for a bridge restart.</summary>
    public const string BootGlyph = "B";

    /// <summary>Marker glyph for a lost heater link.</summary>
    public const string LinkLostGlyph = "!";

    /// <summary>
    /// Vertical markers for bridge restarts (<see cref="BootGlyph"/>) and lost heater links
    /// (<see cref="LinkLostGlyph"/>). Events closer together than 1/40 of the range merge into one
    /// marker, labelled with each glyph once and a count, so labels never pile up.
    /// </summary>
    public static IReadOnlyList<ChartMarker> Markers(IEnumerable<DeviceEventDto> events, DateTimeOffset from, DateTimeOffset to)
    {
        var minSpacing = (to - from) / 40;
        var result = new List<ChartMarker>();
        var cluster = new List<(DateTimeOffset T, string Glyph)>();

        void Flush()
        {
            if (cluster.Count == 0)
            {
                return;
            }

            var glyphs = string.Concat(cluster.Select(c => c.Glyph).Distinct().Order(StringComparer.Ordinal));
            var label = cluster.Count == 1 ? glyphs : string.Create(CultureInfo.InvariantCulture, $"{glyphs}×{cluster.Count}");
            var severity = cluster.Any(c => c.Glyph == LinkLostGlyph) ? "warning" : "info";
            result.Add(new ChartMarker(Ms(cluster[0].T), label, severity));
            cluster.Clear();
        }

        foreach (var e in events.Where(e => e.T >= from && e.T <= to).OrderBy(e => e.T))
        {
            var glyph = e.Type switch
            {
                "boot" => BootGlyph,
                "heaterLinkLost" => LinkLostGlyph,
                _ => null,
            };
            if (glyph is null)
            {
                continue;
            }

            if (cluster.Count > 0 && e.T - cluster[0].T > minSpacing)
            {
                Flush();
            }

            cluster.Add((e.T, glyph));
        }

        Flush();
        return result;
    }

    /// <summary>
    /// The <paramref name="days"/> local days ending with <paramref name="lastDay"/>, oldest first,
    /// including days with no data. An hour counts towards the local day its start falls in.
    /// Simulated (replayed) hours are left out: they are test data, not the heater's use.
    /// </summary>
    public static IReadOnlyList<DayTotal> DailyTotals(
        IEnumerable<HourlyRollupDto> hourly, TimeZoneInfo zone, DateOnly lastDay, int days)
    {
        var firstDay = lastDay.AddDays(1 - days);
        var byDay = hourly
            .Where(h => !h.Simulated)
            .GroupBy(h => DateOnly.FromDateTime(TimeZoneInfo.ConvertTime(h.HourStart, zone).DateTime))
            .ToDictionary(g => g.Key);
        var result = new List<DayTotal>(days);
        for (var day = firstDay; day <= lastDay; day = day.AddDays(1))
        {
            result.Add(byDay.TryGetValue(day, out var hours)
                ? new DayTotal(
                    day,
                    hours.Sum(h => h.EnergyWh) / 1000,
                    hours.Sum(h => h.HeatingSeconds) / 3600,
                    Math.Min(1, hours.Sum(h => h.CoveredSeconds) / LengthOfDay(day, zone).TotalSeconds))
                : new DayTotal(day, 0, 0, 0));
        }

        return result;
    }

    /// <summary>23, 24 or 25 hours, depending on daylight saving changes.</summary>
    private static TimeSpan LengthOfDay(DateOnly day, TimeZoneInfo zone)
    {
        var start = LocalMidnight(day, zone);
        var end = LocalMidnight(day.AddDays(1), zone);
        return end - start;
    }

    public static DateTimeOffset LocalMidnight(DateOnly day, TimeZoneInfo zone)
    {
        var local = day.ToDateTime(TimeOnly.MinValue);
        return new DateTimeOffset(local, zone.GetUtcOffset(local));
    }

    // ----- Specs -----

    /// <summary>Last 24 hours of power, as steps, with heating shaded and events marked.</summary>
    public static ChartSpec Power(IReadOnlyList<TelemetryPointDto> points, IEnumerable<DeviceEventDto> events, DateTimeOffset from, DateTimeOffset to)
    {
        var gap = GapThreshold(points.Select(p => p.T).Order().ToList());
        return new ChartSpec(
            "W",
            [new ChartSeriesSpec("Power", "line", Blue, WithGaps(points, p => p.T, p => p.ElectricityRateW, gap), Step: true)],
            Ms(from),
            Ms(to),
            YSoftMax: 350,
            Bands: HeatingRuns(points, gap),
            Markers: Markers(events, from, to));
    }

    /// <summary>Energy per hour as bars, for the 7- and 30-day views.</summary>
    public static ChartSpec EnergyPerHour(IReadOnlyList<HourlyRollupDto> hourly, IEnumerable<DeviceEventDto> events, DateTimeOffset from, DateTimeOffset to)
    {
        var inRange = hourly.Where(h => h.HourStart >= TrimToHour(from) && h.HourStart <= to).ToList();
        return new ChartSpec(
            "Wh",
            [new ChartSeriesSpec("Energy per hour", "bar", Blue,
                inRange.Select(h => new ChartPoint(Ms(h.HourStart.AddMinutes(30)), Math.Round(h.EnergyWh, 1),
                    string.Create(CultureInfo.CurrentCulture, $"heating {h.HeatingSeconds / 60:0} min"))).ToList())],
            Ms(from),
            Ms(to),
            XFormat: (to - from).TotalDays > 2 ? "date" : "time",
            YSoftMax: 300,
            Markers: Markers(events, from, to));
    }

    /// <summary>Stored energy % from raw (bucketed) telemetry; the energy take is in the tooltip.</summary>
    public static ChartSpec StoredEnergy(IReadOnlyList<TelemetryPointDto> points, DateTimeOffset from, DateTimeOffset to)
    {
        var withPercent = points.Where(p => p.StoredEnergyPercent is not null).ToList();
        var gap = GapThreshold(withPercent.Select(p => p.T).Order().ToList());
        return new ChartSpec(
            "%",
            [new ChartSeriesSpec("Stored energy", "line", Blue,
                WithGaps(withPercent, p => p.T, p => Round(p.StoredEnergyPercent), gap, p => TakeNote(p.PresentEnergyTakeWh)))],
            Ms(from),
            Ms(to),
            YMax: 100);
    }

    /// <summary>Hourly mean stored energy %, for the 7- and 30-day views.</summary>
    public static ChartSpec StoredEnergy(IReadOnlyList<HourlyRollupDto> hourly, DateTimeOffset from, DateTimeOffset to)
    {
        var inRange = hourly.Where(h => h.HourStart >= TrimToHour(from) && h.HourStart <= to && h.StoredEnergyPercentMean is not null);
        return new ChartSpec(
            "%",
            [new ChartSeriesSpec("Stored energy", "line", Blue,
                WithGaps(inRange, h => h.HourStart.AddMinutes(30), h => Round(h.StoredEnergyPercentMean), HourlyGap, h => TakeNote(h.PresentEnergyTakeWh)))],
            Ms(from),
            Ms(to),
            XFormat: (to - from).TotalDays > 2 ? "date" : "time",
            YMax: 100);
    }

    /// <summary>kWh per local day; days under <see cref="DayTotal.FullDay"/> coverage are a separate, faded "partial data" series.</summary>
    public static ChartSpec DailyEnergy(IReadOnlyList<DayTotal> days, TimeZoneInfo zone) =>
        DailyBars(days, zone, "kWh", 2, d => d.Kwh, "Energy", "Energy (partial data)", Blue);

    /// <summary>Hours the heater ran per local day, with the same partial-day treatment.</summary>
    public static ChartSpec DailyHeating(IReadOnlyList<DayTotal> days, TimeZoneInfo zone) =>
        DailyBars(days, zone, "h", 1, d => d.HeatingHours, "Heating", "Heating (partial data)", Orange);

    private static ChartSpec DailyBars(
        IReadOnlyList<DayTotal> days, TimeZoneInfo zone, string unit, int decimals, Func<DayTotal, double> value,
        string fullName, string partialName, int slot)
    {
        ChartPoint Point(DayTotal d, bool show) => new(
            Ms(LocalMidnight(d.Day, zone).AddHours(12)),
            show ? Math.Round(value(d), decimals) : null,
            string.Create(CultureInfo.CurrentCulture, $"data for {d.Coverage:P0} of the day"));

        return new ChartSpec(
            unit,
            [
                new ChartSeriesSpec(fullName, "bar", slot, days.Select(d => Point(d, !d.Partial)).ToList(), Stack: "day"),
                new ChartSeriesSpec(partialName, "bar", slot, days.Select(d => Point(d, d.Partial && d.Coverage > 0)).ToList(), Stack: "day", Faded: true),
            ],
            days.Count == 0 ? 0 : Ms(LocalMidnight(days[0].Day, zone)),
            days.Count == 0 ? 0 : Ms(LocalMidnight(days[^1].Day.AddDays(1), zone)),
            XFormat: "date",
            Decimals: decimals);
    }

    /// <summary>Wi-Fi signal per hour: mean and worst, in dBm (no zero baseline: values are negative).</summary>
    public static ChartSpec WifiSignal(IReadOnlyList<HourlyRollupDto> hourly, DateTimeOffset from, DateTimeOffset to)
    {
        var inRange = InRange(hourly, from, to).Where(h => h.HealthCount > 0).ToList();
        return new ChartSpec(
            "dBm",
            [
                new ChartSeriesSpec("Mean", "line", Blue, WithGaps(inRange, Mid, h => Round(h.RssiMeanDbm), HourlyGap)),
                new ChartSeriesSpec("Worst", "line", Orange, WithGaps(inRange, Mid, h => h.RssiMinDbm, HourlyGap)),
            ],
            Ms(from),
            Ms(to),
            XFormat: (to - from).TotalDays > 2 ? "date" : "time",
            YMin: null);
    }

    /// <summary>Most records waiting on the device per hour; climbs when uploads fail.</summary>
    public static ChartSpec BufferDepth(IReadOnlyList<HourlyRollupDto> hourly, DateTimeOffset from, DateTimeOffset to) =>
        HourlyLine(hourly, from, to, "", "Records waiting", h => h.BufferDepthMax, healthOnly: true);

    /// <summary>Least free heap per hour, in KB.</summary>
    public static ChartSpec FreeMemory(IReadOnlyList<HourlyRollupDto> hourly, DateTimeOffset from, DateTimeOffset to) =>
        HourlyLine(hourly, from, to, "KB", "Free memory", h => h.FreeHeapMinBytes / 1024.0, healthOnly: true);

    /// <summary>Share of each hour with samples, in %.</summary>
    public static ChartSpec Coverage(IReadOnlyList<HourlyRollupDto> hourly, DateTimeOffset from, DateTimeOffset to) =>
        HourlyLine(hourly, from, to, "%", "Data coverage", h => Math.Round(h.CoveredSeconds / 36, 0), healthOnly: false) with { YMax = 100 };

    private static ChartSpec HourlyLine(
        IReadOnlyList<HourlyRollupDto> hourly, DateTimeOffset from, DateTimeOffset to, string unit, string name,
        Func<HourlyRollupDto, double?> value, bool healthOnly)
    {
        var inRange = InRange(hourly, from, to).Where(h => !healthOnly || h.HealthCount > 0);
        return new ChartSpec(
            unit,
            [new ChartSeriesSpec(name, "line", Blue, WithGaps(inRange, Mid, value, HourlyGap))],
            Ms(from),
            Ms(to),
            XFormat: (to - from).TotalDays > 2 ? "date" : "time");
    }

    private static IEnumerable<HourlyRollupDto> InRange(IEnumerable<HourlyRollupDto> hourly, DateTimeOffset from, DateTimeOffset to) =>
        hourly.Where(h => h.HourStart >= TrimToHour(from) && h.HourStart <= to);

    private static DateTimeOffset Mid(HourlyRollupDto h) => h.HourStart.AddMinutes(30);

    private static DateTimeOffset TrimToHour(DateTimeOffset t) =>
        new(t.UtcDateTime.Year, t.UtcDateTime.Month, t.UtcDateTime.Day, t.UtcDateTime.Hour, 0, 0, TimeSpan.Zero);

    private static double? Round(double? v) => v is { } x ? Math.Round(x, 1) : null;

    private static string? TakeNote(int? takeWh) =>
        takeWh is { } w ? string.Create(CultureInfo.CurrentCulture, $"{w:N0} Wh to reheat") : null;
}
