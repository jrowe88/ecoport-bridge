using EcoPort.Cloud.Contracts;
using EcoPort.Cloud.Core.Ingest;
using EcoPort.Cloud.Core.Read;
using EcoPort.Cloud.Core.Rollup;
using EcoPort.Cloud.Core.Storage;
using Microsoft.Extensions.Time.Testing;
using static EcoPort.Cloud.Tests.Requests;

namespace EcoPort.Cloud.Tests;

public class RollupTests
{
    private static readonly DateTimeOffset Hour = new(2026, 11, 20, 14, 0, 0, TimeSpan.Zero);

    private static TelemetryEntity S(double secondsIntoHour, int watts, int opState = 1, int capacityWh = 12000, int takeWh = 3000) => new()
    {
        T = Hour.AddSeconds(secondsIntoHour),
        ElectricityRateW = watts,
        OpState = opState,
        TotalStorageCapacityWh = capacityWh,
        PresentEnergyTakeWh = takeWh,
    };

    private static IEnumerable<TelemetryEntity> Every15s(double fromSecond, double toSecond, int watts, int opState = 1)
    {
        for (var s = fromSecond; s < toSecond; s += 15)
        {
            yield return S(s, watts, opState);
        }
    }

    [Fact]
    public void FullHour_Steady_IntegratesEnergyAndHeating()
    {
        var r = HourlyRollup.Compute("WH001", Hour, Every15s(0, 3600, 240), []);

        Assert.Equal(240, r.SampleCount);
        Assert.Equal(3600, r.CoveredSeconds, 6);
        Assert.Equal(240, r.EnergyWh, 6);
        Assert.Equal(3600, r.HeatingSeconds, 6);
        Assert.Equal(240, r.MeanW!.Value, 6);
        Assert.Equal(240, r.MaxW);
        Assert.Equal(75, r.StoredEnergyPercentMean!.Value, 6);
        Assert.Equal(("WH001", "2026112014"), (r.PartitionKey, r.RowKey));
    }

    [Fact]
    public void Gap_CountsAtMostOneMinutePerSample()
    {
        // 10 minutes of data, nothing for 30 minutes, 20 minutes of data.
        var samples = Every15s(0, 600, 300).Concat(Every15s(2400, 3600, 0, opState: 0));

        var r = HourlyRollup.Compute("WH001", Hour, samples, []);

        // The last sample before the gap stands for 60 s, not 1800 s.
        Assert.Equal(600 + 45 + 1200, r.CoveredSeconds, 6);
        Assert.Equal(300 * 645 / 3600.0, r.EnergyWh, 6);
        Assert.Equal(645, r.HeatingSeconds, 6);
    }

    [Fact]
    public void RowsOutsideTheHour_AreIgnored_AndLastSampleHoldsToHourEnd()
    {
        var samples = new[] { S(-10, 999), S(3590, 360), S(3600, 999) };

        var r = HourlyRollup.Compute("WH001", Hour.AddMinutes(17), samples, []);

        Assert.Equal(Hour, r.HourStart);
        Assert.Equal(1, r.SampleCount);
        Assert.Equal(10, r.CoveredSeconds, 6);
        Assert.Equal(1, r.EnergyWh, 6);
        Assert.Equal(360, r.MaxW);
    }

    [Fact]
    public void ZeroCapacity_StoredEnergyIsNull()
    {
        var r = HourlyRollup.Compute("WH001", Hour, [S(0, 0, capacityWh: 0)], []);

        Assert.Null(r.StoredEnergyPercentMean);
        Assert.Null(r.StoredEnergyPercentMin);
    }

    [Fact]
    public void NoSamples_HealthOnly_HasDiagnosticsButNoPower()
    {
        DeviceEventEntity Health(int minute, int rssi, long buffer, long heap) => new()
        {
            T = Hour.AddMinutes(minute), Kind = RecordKinds.Health, RssiDbm = rssi, BufferDepth = buffer, FreeHeapBytes = heap,
        };
        DeviceEventEntity Event(int minute, string type) => new() { T = Hour.AddMinutes(minute), Kind = RecordKinds.Event, Type = type };

        var r = HourlyRollup.Compute(
            "WH001",
            Hour,
            [],
            [Health(0, -40, 1, 200_000), Health(5, -60, 9, 190_000), Event(1, "boot"), Event(2, "heaterLinkLost"), Event(3, "opStateChanged")]);

        Assert.Equal(0, r.SampleCount);
        Assert.Null(r.MeanW);
        Assert.Equal(0, r.CoveredSeconds);
        Assert.Equal(2, r.HealthCount);
        Assert.Equal(-50, r.RssiMeanDbm!.Value, 6);
        Assert.Equal(-60, r.RssiMinDbm);
        Assert.Equal(9, r.BufferDepthMax);
        Assert.Equal(190_000, r.FreeHeapMinBytes);
        Assert.Equal((3, 1, 1), (r.EventCount, r.Boots, r.HeaterLinkLost));
    }

    [Fact]
    public async Task Ingest_MarksEveryHourTouched_AndIsIdempotent()
    {
        var store = new FakeTableStore();
        var ingestor = new RecordIngestor(store);
        var upload = Upload(
            Sample(1, "2026-10-09T19:59:50Z"),
            Health(2, "2026-10-09T20:00:05Z"),
            Sample(3, "2026-10-09T20:00:10Z"));

        await ingestor.IngestAsync(upload, Now, CancellationToken.None);
        var markers = store.Snapshot(TableNames.RollupPending);
        await ingestor.IngestAsync(upload, Now, CancellationToken.None);

        Assert.Equal(
            ["2026100919", "2026100920"],
            store.Rows<RollupPendingEntity>(TableNames.RollupPending).Select(m => m.RowKey));
        Assert.Equal(markers, store.Snapshot(TableNames.RollupPending));
    }

    [Fact]
    public async Task Processor_SummarisesPendingHours_AndClearsMarkers()
    {
        var store = new FakeTableStore();
        await new RecordIngestor(store).IngestAsync(
            Upload(Sample(1, "2026-10-09T20:00:00Z", rateW: 300), Sample(2, "2026-10-09T20:00:15Z", rateW: 300), Health(3, "2026-10-09T20:01:00Z")),
            Now,
            CancellationToken.None);

        var done = await new RollupProcessor(store).ProcessPendingAsync(10, CancellationToken.None);

        Assert.Equal(1, done);
        Assert.Empty(store.Rows<RollupPendingEntity>(TableNames.RollupPending));
        var rollup = Assert.Single(store.Rows<HourlyRollupEntity>(TableNames.TelemetryHourly));
        Assert.Equal("2026100920", rollup.RowKey);
        Assert.Equal(2, rollup.SampleCount);
        Assert.Equal(1, rollup.HealthCount);
        Assert.Equal(300 * (15 + 60) / 3600.0, rollup.EnergyWh, 6);
    }

    [Fact]
    public async Task Processor_MarkerRewrittenMeanwhile_IsKeptForTheNextRun()
    {
        var store = new FakeTableStore();
        var ingestor = new RecordIngestor(store);
        await ingestor.IngestAsync(Upload(Sample(1, "2026-10-09T20:00:00Z")), Now, CancellationToken.None);
        var late = Upload(Sample(2, "2026-10-09T20:00:15Z"));
        store.BeforeMarkerDelete = (s, _) =>
        {
            s.BeforeMarkerDelete = null;
            ingestor.IngestAsync(late, Now, CancellationToken.None).GetAwaiter().GetResult();
        };
        var processor = new RollupProcessor(store);

        await processor.ProcessPendingAsync(10, CancellationToken.None);
        Assert.Single(store.Rows<RollupPendingEntity>(TableNames.RollupPending));
        Assert.Equal(1, store.Rows<HourlyRollupEntity>(TableNames.TelemetryHourly)[0].SampleCount);

        await processor.ProcessPendingAsync(10, CancellationToken.None);
        Assert.Empty(store.Rows<RollupPendingEntity>(TableNames.RollupPending));
        Assert.Equal(2, store.Rows<HourlyRollupEntity>(TableNames.TelemetryHourly)[0].SampleCount);
    }
}

public class HistoryQueryTests
{
    private readonly FakeTableStore _store = new();
    private readonly FakeTimeProvider _time = new(Now + TimeSpan.FromSeconds(30));
    private readonly DeviceQueries _queries;

    public HistoryQueryTests()
    {
        _store.AddDevice("WH001");
        _queries = new DeviceQueries(_store, _time);
    }

    private async Task IngestAndRoll(params DeviceRecord[] records)
    {
        await new RecordIngestor(_store).IngestAsync(Upload(records), Now, CancellationToken.None);
        await new RollupProcessor(_store).ProcessPendingAsync(100, CancellationToken.None);
    }

    [Fact]
    public async Task Hourly_Default_ReturnsLastMonthOfRollups_OldestFirst()
    {
        await IngestAndRoll(
            Sample(1, "2026-09-01T10:00:00Z"),
            Sample(2, "2026-10-08T10:00:00Z"),
            Sample(3, "2026-10-09T20:30:00Z"));

        var result = await _queries.GetHourlyAsync("WH001", null, null, CancellationToken.None);

        Assert.Equal(200, result.StatusCode);
        Assert.Equal(
            [DateTimeOffset.Parse("2026-10-08T10:00:00Z"), DateTimeOffset.Parse("2026-10-09T20:00:00Z")],
            result.Value!.Select(h => h.HourStart));
    }

    [Fact]
    public async Task Hourly_RangeOver62Days_IsBadRequest()
    {
        var result = await _queries.GetHourlyAsync("WH001", "2026-07-01T00:00:00Z", "2026-10-01T00:00:00Z", CancellationToken.None);

        Assert.Equal(400, result.StatusCode);
        Assert.Contains("62 days", result.Error);
    }

    [Fact]
    public async Task Hourly_UnknownDevice_IsNotFound()
    {
        var result = await _queries.GetHourlyAsync("NOPE", null, null, CancellationToken.None);

        Assert.Equal(404, result.StatusCode);
    }

    [Fact]
    public async Task Events_ReturnsEventsOnly_WithData()
    {
        await IngestAndRoll(
            Event(1, "2026-10-09T20:00:00Z", "boot"),
            Health(2, "2026-10-09T20:05:00Z"),
            Event(3, "2026-10-09T20:10:00Z"));

        var result = await _queries.GetEventsAsync("WH001", null, null, CancellationToken.None);

        Assert.Equal(200, result.StatusCode);
        Assert.Equal(["boot", "opStateChanged"], result.Value!.Select(e => e.Type));
        Assert.Equal(0, result.Value![1].Data!.Value.GetProperty("to").GetInt32());
    }

    [Fact]
    public async Task Telemetry_IncludesEnergyTake()
    {
        await IngestAndRoll(Sample(1, "2026-10-09T20:30:00Z", takeWh: 1234));

        var result = await _queries.GetTelemetryAsync("WH001", null, null, CancellationToken.None);

        Assert.Equal(1234, Assert.Single(result.Value!).PresentEnergyTakeWh);
    }
}
