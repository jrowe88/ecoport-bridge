namespace EcoPort.Cloud.Core.Storage;

/// <summary>Table names. Must match the Bicep storage module.</summary>
public static class TableNames
{
    public const string Devices = "Devices";
    public const string Telemetry = "Telemetry";
    public const string DeviceEvents = "DeviceEvents";
    public const string CurrentState = "CurrentState";

    /// <summary>One summary row per device and UTC hour, written by the rollup timer.</summary>
    public const string TelemetryHourly = "TelemetryHourly";

    /// <summary>Hours that received records since they were last summarised.</summary>
    public const string RollupPending = "RollupPending";

    public static IReadOnlyList<string> All { get; } = [Devices, Telemetry, DeviceEvents, CurrentState, TelemetryHourly, RollupPending];
}
