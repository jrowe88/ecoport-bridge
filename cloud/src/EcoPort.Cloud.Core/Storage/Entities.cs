using Azure;
using Azure.Data.Tables;

namespace EcoPort.Cloud.Core.Storage;

// Table Storage has no unsigned types: u32 values (seq, counters) are stored as Int64.

/// <summary>Base for all rows: the four ITableEntity members.</summary>
public abstract class EntityBase : ITableEntity
{
    public string PartitionKey { get; set; } = "";

    public string RowKey { get; set; } = "";

    public DateTimeOffset? Timestamp { get; set; }

    public ETag ETag { get; set; }
}

/// <summary><c>Telemetry</c>: one raw <c>sample</c> record (immutable).</summary>
public sealed class TelemetryEntity : EntityBase
{
    public long Seq { get; set; }

    public DateTimeOffset T { get; set; }

    public long UptimeMs { get; set; }

    public string BootId { get; set; } = "";

    public bool Simulated { get; set; }

    public int OpState { get; set; }

    public int ElectricityRateW { get; set; }

    public int ElectricityCumulativeWh { get; set; }

    public int TotalStorageCapacityWh { get; set; }

    public int PresentEnergyTakeWh { get; set; }

    public bool? LinkOk { get; set; }

    public long? LinkRetries { get; set; }

    public long? LinkNaks { get; set; }
}

/// <summary><c>DeviceEvents</c>: one raw <c>event</c> or <c>health</c> record (immutable).</summary>
public sealed class DeviceEventEntity : EntityBase
{
    public long Seq { get; set; }

    /// <summary><c>event</c> or <c>health</c>.</summary>
    public string Kind { get; set; } = "";

    public DateTimeOffset T { get; set; }

    public long UptimeMs { get; set; }

    public string BootId { get; set; } = "";

    public bool Simulated { get; set; }

    // event
    public string? Type { get; set; }

    /// <summary>The event's <c>data</c> object as compact JSON.</summary>
    public string? DataJson { get; set; }

    // health
    public int? RssiDbm { get; set; }

    public long? FreeHeapBytes { get; set; }

    public long? BufferDepth { get; set; }

    public string? ResetReason { get; set; }

    /// <summary>Uploads that had failed in a row when the health record was made.</summary>
    public long? UploadFailures { get; set; }

    /// <summary>HTTP status of the device's most recent failed upload, if the server answered.</summary>
    public int? LastUploadStatus { get; set; }

    /// <summary>Transport error kind of the device's most recent failed upload, if it got no usable answer.</summary>
    public string? LastUploadError { get; set; }

    /// <summary>Seconds since the device's last successful upload; null if none since boot.</summary>
    public long? SecondsSinceUpload { get; set; }
}

/// <summary><c>CurrentState</c>: latest raw values per device (PK <c>DEVICE</c>, RK device ID).</summary>
public sealed class CurrentStateEntity : EntityBase
{
    /// <summary>Server time of the last authenticated, valid upload.</summary>
    public DateTimeOffset LastSeen { get; set; }

    /// <summary>Highest seq applied to this row.</summary>
    public long LastSeq { get; set; }

    public string BootId { get; set; } = "";

    public string Firmware { get; set; } = "";

    public bool Simulated { get; set; }

    /// <summary>Seq of the sample the values below came from; null until the first sample.</summary>
    public long? SampleSeq { get; set; }

    public DateTimeOffset? SampleTime { get; set; }

    public int? OpState { get; set; }

    public int? ElectricityRateW { get; set; }

    public int? TotalStorageCapacityWh { get; set; }

    public int? PresentEnergyTakeWh { get; set; }
}

/// <summary>
/// <c>Devices</c>: registry row (PK <c>DEVICE</c>, RK device ID). Written by provisioning; other
/// columns (e.g. <c>CreatedAt</c>) are not read in milestone 1.
/// </summary>
public sealed class DeviceEntity : EntityBase
{
}

/// <summary>
/// <c>TelemetryHourly</c>: summary of one UTC hour of samples and health records (PK device ID,
/// RK <c>yyyyMMddHH</c>). Recomputed from the raw rows whenever the hour receives records, so it
/// is always a pure function of what is stored.
/// </summary>
public sealed class HourlyRollupEntity : EntityBase
{
    public DateTimeOffset HourStart { get; set; }

    public int SampleCount { get; set; }

    /// <summary>Seconds of the hour that samples account for (each holds until the next, at most 60 s).</summary>
    public double CoveredSeconds { get; set; }

    /// <summary>Electricity used: power integrated over the covered seconds.</summary>
    public double EnergyWh { get; set; }

    /// <summary>Covered seconds with op state 1 (running).</summary>
    public double HeatingSeconds { get; set; }

    /// <summary>Time-weighted mean power over the covered seconds; null with no samples.</summary>
    public double? MeanW { get; set; }

    public int? MaxW { get; set; }

    public double? StoredEnergyPercentMean { get; set; }

    public double? StoredEnergyPercentMin { get; set; }

    public double? StoredEnergyPercentMax { get; set; }

    /// <summary>The hour's last sample's energy take, in Wh.</summary>
    public int? PresentEnergyTakeWh { get; set; }

    public int? TotalStorageCapacityWh { get; set; }

    public int HealthCount { get; set; }

    public double? RssiMeanDbm { get; set; }

    public int? RssiMinDbm { get; set; }

    public long? BufferDepthMax { get; set; }

    public long? FreeHeapMinBytes { get; set; }

    /// <summary>Records of kind <c>event</c> in the hour.</summary>
    public int EventCount { get; set; }

    public int Boots { get; set; }

    public int HeaterLinkLost { get; set; }

    /// <summary>True when the hour's last sample was simulated.</summary>
    public bool Simulated { get; set; }
}

/// <summary>
/// <c>RollupPending</c>: an hour that received records since it was last summarised (PK device ID,
/// RK <c>yyyyMMddHH</c>). Written by ingest, deleted by the rollup timer.
/// </summary>
public sealed class RollupPendingEntity : EntityBase
{
}
