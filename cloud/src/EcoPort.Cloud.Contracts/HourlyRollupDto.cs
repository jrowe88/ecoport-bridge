namespace EcoPort.Cloud.Contracts;

/// <summary>
/// One UTC hour of <c>GET /api/devices/{deviceId}/hourly</c>. Energy is power integrated over
/// time (the heater does not report a cumulative meter). Coverage is
/// <see cref="CoveredSeconds"/> / 3600: below 1, part of the hour has no data.
/// </summary>
public sealed record HourlyRollupDto(
    DateTimeOffset HourStart,
    int SampleCount,
    double CoveredSeconds,
    double EnergyWh,
    double HeatingSeconds,
    double? MeanW,
    int? MaxW,
    double? StoredEnergyPercentMean,
    double? StoredEnergyPercentMin,
    double? StoredEnergyPercentMax,
    int? PresentEnergyTakeWh,
    int HealthCount,
    double? RssiMeanDbm,
    int? RssiMinDbm,
    long? BufferDepthMax,
    long? FreeHeapMinBytes,
    int EventCount,
    int Boots,
    int HeaterLinkLost,
    bool Simulated);
