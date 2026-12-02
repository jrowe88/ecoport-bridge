using System.Text.Json;

namespace EcoPort.Cloud.Contracts;

/// <summary>One event of <c>GET /api/devices/{deviceId}/events</c> (kind <c>event</c> only, no health records).</summary>
/// <param name="Type">e.g. <c>boot</c>, <c>opStateChanged</c>, <c>heaterLinkLost</c>.</param>
/// <param name="Data">The event's <c>data</c> object as the device sent it, or null.</param>
public sealed record DeviceEventDto(
    DateTimeOffset T,
    string? Type,
    string BootId,
    JsonElement? Data);
