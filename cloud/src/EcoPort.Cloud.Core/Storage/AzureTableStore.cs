using System.Runtime.CompilerServices;
using Azure;
using Azure.Data.Tables;
using Azure.Identity;
using Microsoft.Extensions.Configuration;

namespace EcoPort.Cloud.Core.Storage;

/// <summary>
/// <see cref="ITableStore"/> on Azure Table Storage (or Azurite). When <paramref name="createTables"/>
/// is true (the Device API), the tables are created on first use if missing. The User API
/// passes false: it only holds a read-only credential, and the tables already exist (Bicep creates
/// them in Azure; the Device API creates them in Azurite).
/// </summary>
public sealed class AzureTableStore(TableServiceClient service, bool createTables = true) : ITableStore
{
    private readonly SemaphoreSlim _initLock = new(1, 1);
    private volatile bool _initialized;

    /// <summary>
    /// <c>Storage:ConnectionString</c> when set (Azurite, SWA managed functions), otherwise
    /// <c>Storage:TableEndpoint</c> with <see cref="DefaultAzureCredential"/> (managed identity).
    /// </summary>
    public static TableServiceClient CreateServiceClient(IConfiguration configuration)
    {
        var connectionString = configuration["Storage:ConnectionString"];
        if (!string.IsNullOrWhiteSpace(connectionString))
        {
            return new TableServiceClient(connectionString);
        }

        var endpoint = configuration["Storage:TableEndpoint"];
        if (string.IsNullOrWhiteSpace(endpoint))
        {
            throw new InvalidOperationException(
                "Set Storage:ConnectionString or Storage:TableEndpoint (app settings Storage__ConnectionString / Storage__TableEndpoint).");
        }

        return new TableServiceClient(new Uri(endpoint), new DefaultAzureCredential());
    }

    public async Task UpsertBatchAsync(string table, IReadOnlyList<ITableEntity> entities, CancellationToken ct)
    {
        if (entities.Count == 0)
        {
            return;
        }

        if (entities.Count > 100)
        {
            throw new ArgumentException("A table transaction holds at most 100 entities.", nameof(entities));
        }

        var pk = entities[0].PartitionKey;
        if (entities.Any(e => e.PartitionKey != pk))
        {
            throw new ArgumentException("A table transaction must be a single partition.", nameof(entities));
        }

        var client = await TableAsync(table, ct).ConfigureAwait(false);
        var actions = entities.Select(e => new TableTransactionAction(TableTransactionActionType.UpsertReplace, e));
        await client.SubmitTransactionAsync(actions, ct).ConfigureAwait(false);
    }

    public async Task<CurrentStateEntity?> GetCurrentStateAsync(string deviceId, CancellationToken ct)
    {
        var client = await TableAsync(TableNames.CurrentState, ct).ConfigureAwait(false);
        var result = await client.GetEntityIfExistsAsync<CurrentStateEntity>(TableKeys.DevicePartition, deviceId, cancellationToken: ct)
            .ConfigureAwait(false);
        return result.HasValue ? result.Value : null;
    }

    public async Task<bool> TryUpsertCurrentStateAsync(CurrentStateEntity entity, ETag ifMatch, CancellationToken ct)
    {
        var client = await TableAsync(TableNames.CurrentState, ct).ConfigureAwait(false);
        try
        {
            if (ifMatch == default)
            {
                await client.AddEntityAsync(entity, ct).ConfigureAwait(false);
            }
            else
            {
                await client.UpdateEntityAsync(entity, ifMatch, TableUpdateMode.Replace, ct).ConfigureAwait(false);
            }

            return true;
        }
        catch (RequestFailedException ex) when (ex.Status is 409 or 412)
        {
            return false;
        }
    }

    public async Task<DeviceEntity?> GetDeviceAsync(string deviceId, CancellationToken ct)
    {
        var client = await TableAsync(TableNames.Devices, ct).ConfigureAwait(false);
        var result = await client.GetEntityIfExistsAsync<DeviceEntity>(TableKeys.DevicePartition, deviceId, cancellationToken: ct)
            .ConfigureAwait(false);
        return result.HasValue ? result.Value : null;
    }

    public async IAsyncEnumerable<DeviceEntity> ListDevicesAsync([EnumeratorCancellation] CancellationToken ct)
    {
        var client = await TableAsync(TableNames.Devices, ct).ConfigureAwait(false);
        var filter = TableClient.CreateQueryFilter($"PartitionKey eq {TableKeys.DevicePartition}");
        await foreach (var e in client.QueryAsync<DeviceEntity>(filter, cancellationToken: ct).ConfigureAwait(false))
        {
            yield return e;
        }
    }

    public async IAsyncEnumerable<TelemetryEntity> QueryTelemetryAsync(
        string deviceId, DateTimeOffset from, DateTimeOffset to, [EnumeratorCancellation] CancellationToken ct)
    {
        if (to < from)
        {
            yield break;
        }

        var client = await TableAsync(TableNames.Telemetry, ct).ConfigureAwait(false);
        var fromDay = from.UtcDateTime.Date;
        var toDay = to.UtcDateTime.Date;
        for (var day = fromDay; day <= toDay; day = day.AddDays(1))
        {
            var pk = TableKeys.TelemetryPartition(deviceId, new DateTimeOffset(day, TimeSpan.Zero));
            var lo = day == fromDay ? TableKeys.TimeOfDay(from) + "_" : "";
            var hi = day == toDay ? TableKeys.TimeOfDay(to) + "_9999999999" : "~";
            var filter = TableClient.CreateQueryFilter($"PartitionKey eq {pk} and RowKey ge {lo} and RowKey le {hi}");
            await foreach (var e in client.QueryAsync<TelemetryEntity>(filter, cancellationToken: ct).ConfigureAwait(false))
            {
                yield return e;
            }
        }
    }

    public async IAsyncEnumerable<DeviceEventEntity> QueryDeviceEventsAsync(
        string deviceId, DateTimeOffset from, DateTimeOffset to, string? kind, [EnumeratorCancellation] CancellationToken ct)
    {
        if (to < from)
        {
            yield break;
        }

        var client = await TableAsync(TableNames.DeviceEvents, ct).ConfigureAwait(false);
        var lo = TableKeys.DeviceEvent(deviceId, from, 0).Rk;
        var hi = TableKeys.DeviceEvent(deviceId, to, uint.MaxValue).Rk;
        var filter = kind is null
            ? TableClient.CreateQueryFilter($"PartitionKey eq {deviceId} and RowKey ge {lo} and RowKey le {hi}")
            : TableClient.CreateQueryFilter($"PartitionKey eq {deviceId} and RowKey ge {lo} and RowKey le {hi} and Kind eq {kind}");
        await foreach (var e in client.QueryAsync<DeviceEventEntity>(filter, cancellationToken: ct).ConfigureAwait(false))
        {
            yield return e;
        }
    }

    public async IAsyncEnumerable<HourlyRollupEntity> QueryHourlyAsync(
        string deviceId, DateTimeOffset from, DateTimeOffset to, [EnumeratorCancellation] CancellationToken ct)
    {
        if (to < from)
        {
            yield break;
        }

        var client = await TableAsync(TableNames.TelemetryHourly, ct).ConfigureAwait(false);
        var lo = TableKeys.Hour(deviceId, from).Rk;
        var hi = TableKeys.Hour(deviceId, to).Rk;
        var filter = TableClient.CreateQueryFilter($"PartitionKey eq {deviceId} and RowKey ge {lo} and RowKey le {hi}");
        await foreach (var e in client.QueryAsync<HourlyRollupEntity>(filter, cancellationToken: ct).ConfigureAwait(false))
        {
            yield return e;
        }
    }

    public async IAsyncEnumerable<RollupPendingEntity> ListRollupPendingAsync(int max, [EnumeratorCancellation] CancellationToken ct)
    {
        var client = await TableAsync(TableNames.RollupPending, ct).ConfigureAwait(false);
        var count = 0;
        await foreach (var e in client.QueryAsync<RollupPendingEntity>(maxPerPage: Math.Min(max, 1000), cancellationToken: ct).ConfigureAwait(false))
        {
            if (count++ >= max)
            {
                yield break;
            }

            yield return e;
        }
    }

    public async Task<bool> TryDeleteRollupPendingAsync(RollupPendingEntity marker, CancellationToken ct)
    {
        var client = await TableAsync(TableNames.RollupPending, ct).ConfigureAwait(false);
        try
        {
            await client.DeleteEntityAsync(marker.PartitionKey, marker.RowKey, marker.ETag, ct).ConfigureAwait(false);
            return true;
        }
        catch (RequestFailedException ex) when (ex.Status is 404 or 412)
        {
            return false;
        }
    }

    private async ValueTask<TableClient> TableAsync(string table, CancellationToken ct)
    {
        if (createTables && !_initialized)
        {
            await _initLock.WaitAsync(ct).ConfigureAwait(false);
            try
            {
                if (!_initialized)
                {
                    foreach (var name in TableNames.All)
                    {
                        await service.CreateTableIfNotExistsAsync(name, ct).ConfigureAwait(false);
                    }

                    _initialized = true;
                }
            }
            finally
            {
                _initLock.Release();
            }
        }

        return service.GetTableClient(table);
    }
}
