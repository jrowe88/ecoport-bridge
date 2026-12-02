using System.Globalization;
using System.Text.Json;
using EcoPort.Cloud.Contracts;
using EcoPort.Cloud.Core.Storage;

namespace EcoPort.Cloud.Core.Read;

/// <summary>Status code plus value or error message for a user API call.</summary>
public sealed record ApiResult<T>(int StatusCode, T? Value, string? Error)
{
    public static ApiResult<T> Ok(T value) => new(200, value, null);

    public static ApiResult<T> NotFound() => new(404, default, null);

    public static ApiResult<T> BadRequest(string error) => new(400, default, error);
}

/// <summary>
/// The user API (<c>/api/devices…</c>) without the Functions plumbing. Access control is done by
/// Static Web Apps route rules (role <c>bench</c>) in milestone 1.
/// </summary>
public sealed class DeviceQueries(ITableStore store, TimeProvider time)
{
    public const int MaxTelemetryPoints = 500;
    public static readonly TimeSpan MaxTelemetryRange = TimeSpan.FromHours(24);

    /// <summary>Default range of the hourly and events endpoints: 32 days, so 30 whole local days always fit.</summary>
    public static readonly TimeSpan DefaultHistoryRange = TimeSpan.FromDays(32);

    /// <summary>Longest range of the hourly and events endpoints.</summary>
    public static readonly TimeSpan MaxHistoryRange = TimeSpan.FromDays(62);

    /// <summary>Most events returned; the newest are kept.</summary>
    public const int MaxEvents = 2000;

    /// <summary><c>GET /api/devices</c>, ordered by device ID.</summary>
    public async Task<IReadOnlyList<DeviceSummaryDto>> ListDevicesAsync(CancellationToken ct)
    {
        var now = time.GetUtcNow();
        var result = new List<DeviceSummaryDto>();
        await foreach (var device in store.ListDevicesAsync(ct).ConfigureAwait(false))
        {
            var state = await store.GetCurrentStateAsync(device.RowKey, ct).ConfigureAwait(false);
            var lastSeen = state?.LastSeen;
            result.Add(new DeviceSummaryDto(device.RowKey, lastSeen, Connectivity.From(lastSeen, now), state?.Simulated ?? false));
        }

        return result.OrderBy(d => d.DeviceId, StringComparer.Ordinal).ToList();
    }

    /// <summary><c>GET /api/devices/{deviceId}/state</c>; 404 when the device is not registered.</summary>
    public async Task<ApiResult<DeviceStateDto>> GetStateAsync(string deviceId, CancellationToken ct)
    {
        if (await store.GetDeviceAsync(deviceId, ct).ConfigureAwait(false) is null)
        {
            return ApiResult<DeviceStateDto>.NotFound();
        }

        var s = await store.GetCurrentStateAsync(deviceId, ct).ConfigureAwait(false);
        var lastSeen = s?.LastSeen;
        return ApiResult<DeviceStateDto>.Ok(new DeviceStateDto(
            deviceId,
            lastSeen,
            Connectivity.From(lastSeen, time.GetUtcNow()),
            s?.Simulated ?? false,
            s?.SampleTime,
            s?.OpState,
            s?.ElectricityRateW,
            s?.TotalStorageCapacityWh,
            s?.PresentEnergyTakeWh,
            StoredEnergy.Percent(s?.TotalStorageCapacityWh, s?.PresentEnergyTakeWh)));
    }

    /// <summary>
    /// <c>GET /api/devices/{deviceId}/telemetry?from=&amp;to=</c> (ISO 8601). Defaults: <c>to</c> = now,
    /// <c>from</c> = <c>to</c> − 24 h. Ranges over 24 h, unparsable or reversed → 400. At most
    /// <see cref="MaxTelemetryPoints"/> points.
    /// </summary>
    public async Task<ApiResult<IReadOnlyList<TelemetryPointDto>>> GetTelemetryAsync(
        string deviceId, string? from, string? to, CancellationToken ct)
    {
        var (error, fromTime, toTime) = await CheckAsync<IReadOnlyList<TelemetryPointDto>>(
            deviceId, from, to, MaxTelemetryRange, MaxTelemetryRange, ct).ConfigureAwait(false);
        if (error is not null)
        {
            return error;
        }

        var points = new List<TelemetryPointDto>();
        await foreach (var e in store.QueryTelemetryAsync(deviceId, fromTime, toTime, ct).ConfigureAwait(false))
        {
            points.Add(new TelemetryPointDto(
                e.T,
                e.OpState,
                e.ElectricityRateW,
                StoredEnergy.Percent(e.TotalStorageCapacityWh, e.PresentEnergyTakeWh),
                e.PresentEnergyTakeWh));
        }

        return ApiResult<IReadOnlyList<TelemetryPointDto>>.Ok(TelemetryDownsampler.Downsample(points, MaxTelemetryPoints));
    }

    /// <summary>
    /// <c>GET /api/devices/{deviceId}/hourly?from=&amp;to=</c>: rollups of the UTC hours from the one
    /// holding <c>from</c> to the one holding <c>to</c>, oldest first. Defaults: <c>to</c> = now,
    /// <c>from</c> = <c>to</c> − <see cref="DefaultHistoryRange"/>; at most <see cref="MaxHistoryRange"/>.
    /// Hours without records have no row.
    /// </summary>
    public async Task<ApiResult<IReadOnlyList<HourlyRollupDto>>> GetHourlyAsync(
        string deviceId, string? from, string? to, CancellationToken ct)
    {
        var (error, fromTime, toTime) = await CheckAsync<IReadOnlyList<HourlyRollupDto>>(
            deviceId, from, to, DefaultHistoryRange, MaxHistoryRange, ct).ConfigureAwait(false);
        if (error is not null)
        {
            return error;
        }

        var result = new List<HourlyRollupDto>();
        await foreach (var h in store.QueryHourlyAsync(deviceId, fromTime, toTime, ct).ConfigureAwait(false))
        {
            result.Add(new HourlyRollupDto(
                h.HourStart, h.SampleCount, h.CoveredSeconds, h.EnergyWh, h.HeatingSeconds, h.MeanW, h.MaxW,
                h.StoredEnergyPercentMean, h.StoredEnergyPercentMin, h.StoredEnergyPercentMax, h.PresentEnergyTakeWh,
                h.HealthCount, h.RssiMeanDbm, h.RssiMinDbm, h.BufferDepthMax, h.FreeHeapMinBytes,
                h.EventCount, h.Boots, h.HeaterLinkLost, h.Simulated));
        }

        return ApiResult<IReadOnlyList<HourlyRollupDto>>.Ok(result);
    }

    /// <summary>
    /// <c>GET /api/devices/{deviceId}/events?from=&amp;to=</c>: events (not health records), oldest
    /// first; the newest <see cref="MaxEvents"/> when there are more. Range rules as for
    /// <see cref="GetHourlyAsync"/>.
    /// </summary>
    public async Task<ApiResult<IReadOnlyList<DeviceEventDto>>> GetEventsAsync(
        string deviceId, string? from, string? to, CancellationToken ct)
    {
        var (error, fromTime, toTime) = await CheckAsync<IReadOnlyList<DeviceEventDto>>(
            deviceId, from, to, DefaultHistoryRange, MaxHistoryRange, ct).ConfigureAwait(false);
        if (error is not null)
        {
            return error;
        }

        var result = new List<DeviceEventDto>();
        await foreach (var e in store.QueryDeviceEventsAsync(deviceId, fromTime, toTime, RecordKinds.Event, ct).ConfigureAwait(false))
        {
            result.Add(new DeviceEventDto(e.T, e.Type, e.BootId, ParseData(e.DataJson)));
        }

        return ApiResult<IReadOnlyList<DeviceEventDto>>.Ok(result.Count > MaxEvents ? result[^MaxEvents..] : result);
    }

    /// <summary>
    /// Parses and checks <c>from</c>/<c>to</c> (defaults: now and now − <paramref name="defaultRange"/>)
    /// and that the device exists. Returns a 400/404 result, or null and the range.
    /// </summary>
    private async Task<(ApiResult<T>? Error, DateTimeOffset From, DateTimeOffset To)> CheckAsync<T>(
        string deviceId, string? from, string? to, TimeSpan defaultRange, TimeSpan maxRange, CancellationToken ct)
    {
        DateTimeOffset toTime = time.GetUtcNow();
        if (!string.IsNullOrEmpty(to) && !TryParse(to, out toTime))
        {
            return (ApiResult<T>.BadRequest("'to' is not an ISO 8601 date/time."), default, default);
        }

        var fromTime = toTime - defaultRange;
        if (!string.IsNullOrEmpty(from) && !TryParse(from, out fromTime))
        {
            return (ApiResult<T>.BadRequest("'from' is not an ISO 8601 date/time."), default, default);
        }

        if (fromTime >= toTime)
        {
            return (ApiResult<T>.BadRequest("'from' must be before 'to'."), default, default);
        }

        if (toTime - fromTime > maxRange)
        {
            var limit = maxRange.TotalHours <= 24
                ? string.Create(CultureInfo.InvariantCulture, $"{maxRange.TotalHours:0} hours")
                : string.Create(CultureInfo.InvariantCulture, $"{maxRange.TotalDays:0} days");
            return (ApiResult<T>.BadRequest($"The range may be at most {limit}."), default, default);
        }

        if (await store.GetDeviceAsync(deviceId, ct).ConfigureAwait(false) is null)
        {
            return (ApiResult<T>.NotFound(), default, default);
        }

        return (null, fromTime, toTime);
    }

    private static JsonElement? ParseData(string? json)
    {
        if (string.IsNullOrEmpty(json))
        {
            return null;
        }

        try
        {
            using var doc = JsonDocument.Parse(json);
            return doc.RootElement.Clone();
        }
        catch (JsonException)
        {
            return null;
        }
    }

    private static bool TryParse(string value, out DateTimeOffset result) =>
        DateTimeOffset.TryParse(
            value,
            CultureInfo.InvariantCulture,
            DateTimeStyles.AssumeUniversal | DateTimeStyles.AdjustToUniversal,
            out result);
}
