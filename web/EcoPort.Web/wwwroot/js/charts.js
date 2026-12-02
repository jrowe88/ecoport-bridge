// Renders the dashboard's ChartSpec (Services/ChartSpec.cs) with Apache ECharts.
// ECharts (wwwroot/lib/echarts, Apache-2.0) is loaded on first use, so pages without charts don't pay for it.

// Categorical palette, fixed slot order, light and dark steps (validated set; see the dataviz reference palette).
const SLOTS = {
    light: ['#2a78d6', '#eb6834', '#1baf7a', '#eda100'],
    dark: ['#3987e5', '#d95926', '#199e70', '#c98500'],
};
const WARNING = { light: '#b25c00', dark: '#e8a33d' };

let loading;
function loadECharts() {
    if (globalThis.echarts) {
        return Promise.resolve(globalThis.echarts);
    }
    loading ??= new Promise((resolve, reject) => {
        const script = document.createElement('script');
        script.src = 'lib/echarts/echarts.min.js';
        script.onload = () => resolve(globalThis.echarts);
        script.onerror = () => { loading = undefined; reject(new Error('Could not load the chart library.')); };
        document.head.appendChild(script);
    });
    return loading;
}

const charts = new WeakMap();

/** Draws (or redraws) a chart into element. */
export async function render(element, spec) {
    if (!element) {
        return;
    }
    const echarts = await loadECharts();
    let entry = charts.get(element);
    if (!entry) {
        const chart = echarts.init(element, null, { renderer: 'svg' });
        const observer = new ResizeObserver(() => chart.resize());
        observer.observe(element);
        entry = { chart, observer };
        charts.set(element, entry);
    }
    entry.chart.setOption(toOption(spec, themeOf(element)), { notMerge: true });
}

export function dispose(element) {
    const entry = element && charts.get(element);
    if (entry) {
        entry.observer.disconnect();
        entry.chart.dispose();
        charts.delete(element);
    }
}

/** Light or dark from the nearest painted background, so it follows MudBlazor's theme. */
function themeOf(element) {
    let node = element;
    let bg = 'rgba(0, 0, 0, 0)';
    while (node && node.nodeType === 1) {
        bg = getComputedStyle(node).backgroundColor;
        if (!/rgba\(.*,\s*0\)$/.test(bg) && bg !== 'transparent') {
            break;
        }
        node = node.parentElement;
    }
    const [r, g, b] = (bg.match(/\d+(\.\d+)?/g) ?? ['255', '255', '255']).map(Number);
    const mode = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255 < 0.5 ? 'dark' : 'light';
    const text = getComputedStyle(element).color;
    return { mode, text, muted: withAlpha(text, 0.6), grid: withAlpha(text, 0.12), surface: bg };
}

function withAlpha(rgb, alpha) {
    const [r, g, b] = (rgb.match(/\d+(\.\d+)?/g) ?? ['0', '0', '0']).map(Number);
    return `rgba(${r}, ${g}, ${b}, ${alpha})`;
}

const timeFmt = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit' });
const dayFmt = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });
const fullFmt = new Intl.DateTimeFormat(undefined, { weekday: 'short', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
const dateOnlyFmt = new Intl.DateTimeFormat(undefined, { weekday: 'short', month: 'short', day: 'numeric' });

function toOption(spec, theme) {
    const color = (slot) => SLOTS[theme.mode][(slot - 1) % SLOTS[theme.mode].length];
    const numberFmt = new Intl.NumberFormat(undefined, { maximumFractionDigits: spec.decimals });
    const bands = spec.bands ?? [];
    const markers = spec.markers ?? [];

    const series = spec.series.map((s, i) => {
        const base = {
            name: s.name,
            type: s.kind,
            color: color(s.slot),
            data: s.points.map(p => ({ value: [p.t, p.v], note: p.note })),
            emphasis: { disabled: s.kind === 'line' },
        };
        const extra = s.kind === 'bar'
            ? {
                stack: s.stack ?? undefined,
                barMaxWidth: 28,
                barMinWidth: 1,
                itemStyle: { color: color(s.slot), opacity: s.faded ? 0.4 : 1, borderRadius: [4, 4, 0, 0] },
            }
            : {
                step: s.step ? 'end' : false,
                // A point with a gap (or the edge) on both sides would be invisible as a line: give it a dot.
                showSymbol: true,
                symbolSize: (value, params) => isolated(s.points, params.dataIndex) ? 7 : 0,
                connectNulls: false,
                lineStyle: { width: 2 },
            };
        if (i === 0) {
            extra.markArea = bands.length === 0 ? undefined : {
                silent: true,
                itemStyle: { color: color(2), opacity: 0.16 },
                data: bands.map(b => [{ xAxis: b.from }, { xAxis: b.to }]),
            };
            extra.markLine = markers.length === 0 ? undefined : {
                silent: true,
                symbol: 'none',
                animation: false,
                data: markers.map(m => ({
                    xAxis: m.t,
                    lineStyle: { type: 'dashed', width: 1, color: m.severity === 'warning' ? WARNING[theme.mode] : theme.muted },
                    label: { formatter: m.label, color: m.severity === 'warning' ? WARNING[theme.mode] : theme.muted, fontSize: 11, fontWeight: 'bold', position: 'end', distance: 2 },
                })),
            };
        }
        return { ...base, ...extra };
    });

    // The heating shading gets a legend entry of its own, so it is not explained by color alone.
    if (bands.length > 0) {
        series.push({ name: 'Heater running', type: 'line', data: [], color: color(2), lineStyle: { width: 8, opacity: 0.3 }, showSymbol: false });
    }

    const showLegend = series.length >= 2;
    const xLabel = spec.xFormat === 'date'
        ? (v) => dayFmt.format(v)
        : (v) => {
            const d = new Date(v);
            return d.getHours() === 0 && d.getMinutes() === 0 ? dayFmt.format(d) : timeFmt.format(d);
        };

    return {
        animation: false,
        aria: { enabled: true },
        textStyle: { color: theme.text, fontFamily: 'Roboto, Helvetica, Arial, sans-serif' },
        grid: { left: 8, right: 16, top: (showLegend ? 36 : 16) + (markers.length > 0 ? 16 : 0), bottom: 8, containLabel: true },
        legend: showLegend ? { top: 0, left: 0, textStyle: { color: theme.text }, itemWidth: 14, itemHeight: 8 } : { show: false },
        tooltip: {
            trigger: 'axis',
            axisPointer: { type: 'line', lineStyle: { color: theme.muted } },
            backgroundColor: theme.surface,
            borderColor: theme.grid,
            textStyle: { color: theme.text },
            formatter: (items) => {
                const list = (Array.isArray(items) ? items : [items]).filter(p => p.value && p.value[1] !== null && p.value[1] !== undefined);
                if (list.length === 0) {
                    return '';
                }
                const t = list[0].value[0];
                const head = spec.xFormat === 'date' && spec.series[0]?.kind === 'bar' ? dateOnlyFmt.format(t) : fullFmt.format(t);
                const rows = list.map(p => {
                    const note = p.data?.note ? ` <span style="opacity:.7">(${escapeHtml(p.data.note)})</span>` : '';
                    return `${p.marker}${escapeHtml(p.seriesName)}: <b>${numberFmt.format(p.value[1])} ${escapeHtml(spec.unit)}</b>${note}`;
                });
                return `<div style="font-size:12px">${escapeHtml(head)}<br/>${rows.join('<br/>')}</div>`;
            },
        },
        xAxis: {
            type: 'time',
            min: spec.xMin,
            max: spec.xMax,
            axisLine: { lineStyle: { color: theme.grid } },
            axisTick: { show: false },
            axisLabel: { color: theme.muted, formatter: xLabel, hideOverlap: true },
            splitLine: { show: false },
        },
        yAxis: {
            type: 'value',
            min: spec.yMin ?? undefined,
            max: spec.yMax ?? (spec.ySoftMax ? (v) => Math.max(v.max, spec.ySoftMax) : undefined),
            minInterval: spec.decimals === 0 ? 1 : undefined,
            scale: spec.yMin === null || spec.yMin === undefined,
            axisLabel: { color: theme.muted, formatter: (v) => `${numberFmt.format(v)} ${spec.unit}` },
            splitLine: { lineStyle: { color: theme.grid } },
        },
        series,
    };
}

function isolated(points, i) {
    const has = (j) => j >= 0 && j < points.length && points[j].v !== null && points[j].v !== undefined;
    return has(i) && !has(i - 1) && !has(i + 1);
}

function escapeHtml(text) {
    return String(text).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}
