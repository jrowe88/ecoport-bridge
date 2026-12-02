using EcoPort.Cloud.Contracts;
using EcoPort.Cloud.Core.Read;
using EcoPort.Cloud.Core.Storage;

namespace EcoPort.Cloud.Core.Rollup;

/// <summary>Summarises one UTC hour of raw rows into a <see cref="HourlyRollupEntity"/>.</summary>
public static class HourlyRollup
{
    /// <summary>
    /// Longest time one sample stands for. Samples come every 15 s; past this, the time until the
    /// next sample is a gap (device off, or samples dropped during an outage), not data.
    /// </summary>
    public static readonly TimeSpan MaxHold = TimeSpan.FromSeconds(60);

    /// <summary>
    /// Each sample holds its values until the next sample or the end of the hour, at most
    /// <see cref="MaxHold"/>. Only rows inside <c>[hourStart, hourStart + 1 h)</c> count, so the
    /// result depends on this hour's rows alone and recomputing it is idempotent.
    /// </summary>
    public static HourlyRollupEntity Compute(
        string deviceId,
        DateTimeOffset hourStart,
        IEnumerable<TelemetryEntity> samples,
        IEnumerable<DeviceEventEntity> events)
    {
        hourStart = TableKeys.HourStart(hourStart);
        var hourEnd = hourStart.AddHours(1);
        var (pk, rk) = TableKeys.Hour(deviceId, hourStart);
        var rollup = new HourlyRollupEntity { PartitionKey = pk, RowKey = rk, HourStart = hourStart };

        var s = samples.Where(x => x.T >= hourStart && x.T < hourEnd).OrderBy(x => x.T).ThenBy(x => x.Seq).ToList();
        var percents = new List<double>();
        for (var i = 0; i < s.Count; i++)
        {
            var end = i + 1 < s.Count ? s[i + 1].T : hourEnd;
            var held = Math.Clamp((end - s[i].T).TotalSeconds, 0, MaxHold.TotalSeconds);
            rollup.CoveredSeconds += held;
            rollup.EnergyWh += s[i].ElectricityRateW * held / 3600;
            if (s[i].OpState == 1)
            {
                rollup.HeatingSeconds += held;
            }

            if (StoredEnergy.Percent(s[i].TotalStorageCapacityWh, s[i].PresentEnergyTakeWh) is { } p)
            {
                percents.Add(p);
            }
        }

        rollup.SampleCount = s.Count;
        if (s.Count > 0)
        {
            var last = s[^1];
            rollup.MeanW = rollup.CoveredSeconds > 0 ? rollup.EnergyWh * 3600 / rollup.CoveredSeconds : last.ElectricityRateW;
            rollup.MaxW = s.Max(x => x.ElectricityRateW);
            rollup.PresentEnergyTakeWh = last.PresentEnergyTakeWh;
            rollup.TotalStorageCapacityWh = last.TotalStorageCapacityWh;
            rollup.Simulated = last.Simulated;
        }

        if (percents.Count > 0)
        {
            rollup.StoredEnergyPercentMean = percents.Average();
            rollup.StoredEnergyPercentMin = percents.Min();
            rollup.StoredEnergyPercentMax = percents.Max();
        }

        var e = events.Where(x => x.T >= hourStart && x.T < hourEnd).ToList();
        var health = e.Where(x => x.Kind == RecordKinds.Health).ToList();
        rollup.HealthCount = health.Count;
        var rssi = health.Where(x => x.RssiDbm.HasValue).Select(x => x.RssiDbm!.Value).ToList();
        if (rssi.Count > 0)
        {
            rollup.RssiMeanDbm = rssi.Average();
            rollup.RssiMinDbm = rssi.Min();
        }

        rollup.BufferDepthMax = health.Max(x => x.BufferDepth);
        rollup.FreeHeapMinBytes = health.Min(x => x.FreeHeapBytes);

        var real = e.Where(x => x.Kind == RecordKinds.Event).ToList();
        rollup.EventCount = real.Count;
        rollup.Boots = real.Count(x => x.Type == "boot");
        rollup.HeaterLinkLost = real.Count(x => x.Type == "heaterLinkLost");
        return rollup;
    }
}
