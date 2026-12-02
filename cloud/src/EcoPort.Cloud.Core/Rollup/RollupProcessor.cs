using EcoPort.Cloud.Core.Storage;
using Microsoft.Extensions.Logging;
using Microsoft.Extensions.Logging.Abstractions;

namespace EcoPort.Cloud.Core.Rollup;

/// <summary>
/// Recomputes the hourly rollups that ingest marked as pending. A marker is deleted only if it
/// is unchanged since it was read, so records that arrive for the hour while it is being
/// summarised get it summarised again on the next run.
/// </summary>
public sealed class RollupProcessor(ITableStore store, ILogger<RollupProcessor>? logger = null)
{
    private readonly ILogger _logger = logger ?? NullLogger<RollupProcessor>.Instance;

    /// <summary>Processes up to <paramref name="max"/> pending hours; returns how many were summarised.</summary>
    public async Task<int> ProcessPendingAsync(int max, CancellationToken ct)
    {
        var markers = new List<RollupPendingEntity>();
        await foreach (var m in store.ListRollupPendingAsync(max, ct).ConfigureAwait(false))
        {
            markers.Add(m);
        }

        foreach (var marker in markers)
        {
            await RecomputeAsync(marker.PartitionKey, TableKeys.HourStart(marker.RowKey), ct).ConfigureAwait(false);
            await store.TryDeleteRollupPendingAsync(marker, ct).ConfigureAwait(false);
        }

        if (markers.Count > 0)
        {
            _logger.LogInformation("Summarised {Count} pending hours.", markers.Count);
        }

        return markers.Count;
    }

    /// <summary>Rebuilds one device-hour from its raw rows.</summary>
    public async Task RecomputeAsync(string deviceId, DateTimeOffset hourStart, CancellationToken ct)
    {
        // Both queries are inclusive at the top; the rollup itself ignores rows at hourEnd.
        var hourEnd = hourStart.AddHours(1);
        var samples = new List<TelemetryEntity>();
        await foreach (var t in store.QueryTelemetryAsync(deviceId, hourStart, hourEnd, ct).ConfigureAwait(false))
        {
            samples.Add(t);
        }

        var events = new List<DeviceEventEntity>();
        await foreach (var e in store.QueryDeviceEventsAsync(deviceId, hourStart, hourEnd, kind: null, ct).ConfigureAwait(false))
        {
            events.Add(e);
        }

        var rollup = HourlyRollup.Compute(deviceId, hourStart, samples, events);
        await store.UpsertBatchAsync(TableNames.TelemetryHourly, [rollup], ct).ConfigureAwait(false);
    }
}
