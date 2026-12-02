using EcoPort.Cloud.Core.Rollup;
using Microsoft.Azure.Functions.Worker;
using Microsoft.Extensions.Logging;

namespace EcoPort.Cloud.Device;

/// <summary>
/// Every 5 minutes, summarises the hours that received records into <c>TelemetryHourly</c>.
/// Works in batches until nothing is pending or the time budget is used, so a backlog (a long
/// outage catching up, or a backfill) drains over a few runs.
/// </summary>
public sealed class RollupFunction(RollupProcessor processor, ILogger<RollupFunction> logger)
{
    private const int BatchSize = 100;
    private static readonly TimeSpan Budget = TimeSpan.FromMinutes(4);

    [Function("Rollup")]
    public async Task Run([TimerTrigger("0 */5 * * * *")] TimerInfo timer, CancellationToken ct)
    {
        var started = DateTimeOffset.UtcNow;
        var total = 0;
        int done;
        do
        {
            done = await processor.ProcessPendingAsync(BatchSize, ct);
            total += done;
        }
        while (done == BatchSize && DateTimeOffset.UtcNow - started < Budget);

        if (total > 0)
        {
            logger.LogInformation("Rollup run summarised {Total} hours.", total);
        }
    }
}
