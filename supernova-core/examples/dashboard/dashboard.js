/**
 * Supernova Environmental Dashboard
 * Data visualization, interactive terminal commands, and XSS-safe DOM updates.
 */

const UPDATE_INTERVAL = 60000;

const dashboardState = {
    emissions: {
        total: 0,
        change: 0,
        byCountry: {},
        history: []
    },
    miners: [],
    treasury: {
        balance: 0,
        change: 0,
        recAllocation: 75,
        offsetAllocation: 15,
        researchAllocation: 5,
        communityAllocation: 5
    },
    hardware: {},
    timeframe: 'daily',
    searchQuery: '',
    verifiedOnly: false
};

const emissionsFactors = {
    USA: { iea2021: 366.5, ifi2020: 416, watttime: 1136 },
    CHN: { iea2021: 446.3, ifi2020: 899 },
    RUS: { iea2020: 359, ifi2020: 476 },
    DEU: { iea2021: 356.1, ifi2020: 650, watttime: 1685 },
    GBR: { iea2021: 220, ifi2020: 380, watttime: 943 },
    IND: { iea2021: 691.5, ifi2020: 951 },
    JPN: { iea2021: 461.3, ifi2020: 471 },
    CAN: { iea2021: 121.5, ifi2020: 372, watttime: 1069 },
    BRA: { iea2021: 132.8, ifi2020: 284 },
    FRA: { iea2021: 54.1, ifi2020: 158, watttime: 846 },
    AUS: { iea2021: 649.1, ifi2020: 808, watttime: 1409 },
    ZAF: { iea2021: 890.6, ifi2020: 1070 },
    ISL: { iea2021: 0.1, ifi2020: 0 },
    NOR: { iea2021: 4.1, ifi2020: 47, watttime: 536 },
    SWE: { iea2021: 14.4, ifi2020: 68, watttime: 1724 }
};

const hardwareEfficiency = {
    'Antminer S19 Pro': 29.5,
    'Antminer S19 XP': 21.5,
    'Whatsminer M30S++': 31.0,
    'Avalon A1246': 38.0,
    'Antminer S9': 98.0,
    'MicroBT M50': 26.0,
    'Custom ASIC': 24.0
};

let charts = {};
let refreshTimer = null;

function getFormattedTime() {
    return new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

function showError(msg) {
    const el = document.getElementById('error-message');
    const txt = document.getElementById('error-text');
    if (txt) txt.textContent = msg;
    if (el) el.classList.add('visible');
}

function hideError() {
    const el = document.getElementById('error-message');
    if (el) el.classList.remove('visible');
}

function applyTheme(theme) {
    document.documentElement.setAttribute('data-theme', theme);
    try { localStorage.setItem('sn-env-theme', theme); } catch (_) {}
    const btn = document.getElementById('themeToggle');
    if (btn) btn.textContent = theme === 'dark' ? '☀ Light' : '☾ Dark';
    updateChartTheme(theme);
}

function updateChartTheme(theme) {
    if (typeof Chart === 'undefined') return;
    const textColor = theme === 'dark' ? '#98a2b3' : '#475569';
    const gridColor = theme === 'dark' ? 'rgba(255,255,255,0.06)' : 'rgba(15,23,42,0.07)';
    Object.values(charts).forEach(ch => {
        if (!ch || !ch.options) return;
        if (ch.options.plugins?.legend?.labels) {
            ch.options.plugins.legend.labels.color = textColor;
        }
        if (ch.options.scales) {
            Object.values(ch.options.scales).forEach(scale => {
                if (scale.ticks) scale.ticks.color = textColor;
                if (scale.grid) scale.grid.color = gridColor;
                if (scale.title) scale.title.color = textColor;
            });
        }
        ch.update();
    });
}

document.addEventListener('DOMContentLoaded', () => {
    const savedTheme = (() => { try { return localStorage.getItem('sn-env-theme'); } catch (_) { return null; } })();
    applyTheme(savedTheme || 'dark');

    initializeUI();
    fetchDashboardData();
    refreshTimer = setInterval(fetchDashboardData, UPDATE_INTERVAL);

    document.getElementById('refreshButton')?.addEventListener('click', manualRefresh);
    document.getElementById('debugToggle')?.addEventListener('change', toggleDebugMode);
    document.getElementById('dismissErrorBtn')?.addEventListener('click', hideError);
    document.getElementById('themeToggle')?.addEventListener('click', () => {
        const next = document.documentElement.getAttribute('data-theme') === 'dark' ? 'light' : 'dark';
        applyTheme(next);
    });

    document.getElementById('dailyTab')?.addEventListener('click', () => setTimeframe('daily'));
    document.getElementById('weeklyTab')?.addEventListener('click', () => setTimeframe('weekly'));
    document.getElementById('monthlyTab')?.addEventListener('click', () => setTimeframe('monthly'));

    document.getElementById('show-verified-only')?.addEventListener('change', (e) => {
        dashboardState.verifiedOnly = e.target.checked;
        updateMinersTable(dashboardState.miners, dashboardState.verifiedOnly, dashboardState.searchQuery);
    });

    document.getElementById('minerSearch')?.addEventListener('input', (e) => {
        dashboardState.searchQuery = e.target.value;
        updateMinersTable(dashboardState.miners, dashboardState.verifiedOnly, dashboardState.searchQuery);
    });

    // Interactive terminal prompt
    document.getElementById('terminalForm')?.addEventListener('submit', (e) => {
        e.preventDefault();
        const input = document.getElementById('terminalInput');
        if (!input) return;
        runCommand(input.value);
        input.value = '';
    });

    document.querySelectorAll('.chip[data-cmd]').forEach(chip => {
        chip.addEventListener('click', () => runCommand(chip.dataset.cmd));
    });

    document.addEventListener('keydown', (e) => {
        if (e.target.tagName === 'INPUT' || e.target.tagName === 'TEXTAREA') return;
        if (e.key === '/') {
            e.preventDefault();
            document.getElementById('terminalInput')?.focus();
        }
    });
});

function initializeUI() {
    const ts = document.getElementById('lastUpdatedTime');
    if (ts) ts.textContent = getFormattedTime();
    initializeCharts();
}

function initializeCharts() {
    if (typeof Chart === 'undefined') return;
    const isDark = document.documentElement.getAttribute('data-theme') !== 'light';
    const textColor = isDark ? '#98a2b3' : '#475569';
    const gridColor = isDark ? 'rgba(255,255,255,0.06)' : 'rgba(15,23,42,0.07)';
    const monoFont = { family: 'ui-monospace, JetBrains Mono, monospace', size: 11 };

    const emissionsCtx = document.getElementById('emissions-chart')?.getContext('2d');
    if (emissionsCtx) {
        charts.emissions = new Chart(emissionsCtx, {
            type: 'line',
            data: {
                labels: generateTimeLabels(12, 'daily'),
                datasets: [{
                    label: 'Carbon Emissions (tCO2e)',
                    data: generateRandomData(12, 500, 1000),
                    borderColor: '#10b981',
                    backgroundColor: 'rgba(16, 185, 129, 0.14)',
                    borderWidth: 2,
                    pointRadius: 2.5,
                    pointHoverRadius: 5,
                    tension: 0.35,
                    fill: true
                }]
            },
            options: {
                responsive: true,
                maintainAspectRatio: false,
                plugins: {
                    legend: { labels: { color: textColor, font: monoFont } }
                },
                scales: {
                    y: {
                        beginAtZero: true,
                        ticks: { color: textColor, font: monoFont },
                        grid: { color: gridColor }
                    },
                    x: {
                        ticks: { color: textColor, font: monoFont },
                        grid: { color: gridColor }
                    }
                }
            }
        });
    }

    const treasuryCtx = document.getElementById('treasury-chart')?.getContext('2d');
    if (treasuryCtx) {
        charts.treasury = new Chart(treasuryCtx, {
            type: 'doughnut',
            data: {
                labels: ['RECs', 'Carbon Offsets', 'Research', 'Community'],
                datasets: [{
                    data: [75, 15, 5, 5],
                    backgroundColor: ['#10b981', '#f59e0b', '#22d3ee', '#a78bfa'],
                    borderColor: 'transparent',
                    hoverOffset: 6
                }]
            },
            options: {
                responsive: true,
                maintainAspectRatio: false,
                cutout: '68%',
                plugins: {
                    legend: { position: 'right', labels: { color: textColor, font: monoFont, boxWidth: 12 } }
                }
            }
        });
    }

    const hardwareCtx = document.getElementById('hardware-chart')?.getContext('2d');
    if (hardwareCtx) {
        charts.hardware = new Chart(hardwareCtx, {
            type: 'bar',
            data: {
                labels: Object.keys(hardwareEfficiency),
                datasets: [{
                    label: 'Miners',
                    data: generateRandomData(Object.keys(hardwareEfficiency).length, 5, 50),
                    backgroundColor: 'rgba(34, 211, 238, 0.72)',
                    borderRadius: 4
                }]
            },
            options: {
                indexAxis: 'y',
                responsive: true,
                maintainAspectRatio: false,
                plugins: { legend: { display: false } },
                scales: {
                    x: { ticks: { color: textColor, font: monoFont }, grid: { color: gridColor } },
                    y: { ticks: { color: textColor, font: monoFont }, grid: { display: false } }
                }
            }
        });
    }

    const energyCtx = document.getElementById('energy-chart')?.getContext('2d');
    if (energyCtx) {
        charts.energy = new Chart(energyCtx, {
            type: 'doughnut',
            data: {
                labels: ['Solar', 'Hydro', 'Wind', 'Geothermal', 'Mixed Renewables', 'Mixed Grid'],
                datasets: [{
                    data: [22, 26, 18, 8, 16, 10],
                    backgroundColor: ['#f59e0b', '#22d3ee', '#10b981', '#a78bfa', '#34d399', '#64748b'],
                    borderColor: 'transparent'
                }]
            },
            options: {
                responsive: true,
                maintainAspectRatio: false,
                cutout: '62%',
                plugins: {
                    legend: { position: 'right', labels: { color: textColor, font: monoFont, boxWidth: 12 } }
                }
            }
        });
    }
}

function fetchDashboardData() {
    const overlay = document.getElementById('loading-overlay');
    if (overlay) overlay.style.display = 'flex';

    Promise.all([
        simulateFetchEmissionsData(),
        simulateFetchMinerData(),
        simulateFetchTreasuryData(),
        simulateFetchHardwareData()
    ])
        .then(([emissions, miners, treasury, hardware]) => {
            dashboardState.emissions = emissions;
            dashboardState.miners = miners;
            dashboardState.treasury = treasury;
            dashboardState.hardware = hardware;

            updateDashboardUI();
            const ts = document.getElementById('lastUpdatedTime');
            if (ts) ts.textContent = getFormattedTime();
            const debugToggle = document.getElementById('debugToggle');
            if (debugToggle?.checked) renderDebugPanel();
        })
        .catch(() => showError('Failed to load environmental dashboard telemetry'))
        .finally(() => {
            if (overlay) overlay.style.display = 'none';
        });
}

function simulateFetchEmissionsData() {
    return new Promise(resolve => {
        setTimeout(() => {
            const totalEmissions = Math.round(Math.random() * 500 + 800);
            resolve({
                total: totalEmissions,
                change: Math.round((Math.random() * 20) - 10),
                byCountry: {
                    USA: Math.round(totalEmissions * 0.3),
                    CHN: Math.round(totalEmissions * 0.25),
                    RUS: Math.round(totalEmissions * 0.15),
                    DEU: Math.round(totalEmissions * 0.1),
                    GBR: Math.round(totalEmissions * 0.05),
                    Other: Math.round(totalEmissions * 0.15)
                },
                history: generateRandomData(12, Math.round(totalEmissions * 0.8), Math.round(totalEmissions * 1.2))
            });
        }, 200);
    });
}

function simulateFetchMinerData() {
    return new Promise(resolve => {
        setTimeout(() => {
            const miners = [];
            for (let i = 0; i < 25; i++) {
                const country = getRandomKey(emissionsFactors);
                const hardware = getRandomKey(hardwareEfficiency);
                const renewablePercentage = Math.random() > 0.35 ? Math.round(Math.random() * 100) : 0;
                const isREC = renewablePercentage > 0 && Math.random() > 0.3;

                let status;
                if (renewablePercentage > 80) {
                    status = Math.random() > 0.2 ? 'Verified' : 'Pending';
                } else if (renewablePercentage > 30) {
                    status = Math.random() > 0.5 ? 'Pending' : 'Verified';
                } else {
                    status = Math.random() > 0.7 ? 'Pending' : 'None';
                }

                const energySource = getEnergySourceFromRenewable(renewablePercentage);
                const footprint = calculateFootprint(hardware, country, renewablePercentage);

                miners.push({
                    id: `miner_${String(i).padStart(2, '0')}_${Math.random().toString(36).substring(2, 7)}`,
                    country,
                    hardware,
                    energySource,
                    renewablePercentage,
                    isREC,
                    status,
                    carbonFootprint: footprint,
                    feeDiscount: calculateFeeDiscount(renewablePercentage, isREC, status)
                });
            }
            miners.sort((a, b) => b.renewablePercentage - a.renewablePercentage);
            resolve(miners);
        }, 200);
    });
}

function simulateFetchTreasuryData() {
    return new Promise(resolve => {
        setTimeout(() => {
            const balance = (Math.random() * 0.5 + 0.1).toFixed(4);
            resolve({
                balance,
                change: Math.round((Math.random() * 30) - 5),
                recAllocation: 75,
                offsetAllocation: 15,
                researchAllocation: 5,
                communityAllocation: 5,
                recPurchased: (balance * 0.75 * 0.8).toFixed(4),
                offsetPurchased: (balance * 0.15 * 0.7).toFixed(4)
            });
        }, 200);
    });
}

function simulateFetchHardwareData() {
    return new Promise(resolve => {
        setTimeout(() => {
            const data = {};
            Object.keys(hardwareEfficiency).forEach(hw => {
                data[hw] = Math.floor(Math.random() * 50) + 5;
            });
            resolve(data);
        }, 200);
    });
}

function updateDashboardUI() {
    document.getElementById('total-energy').textContent = `${Math.round(dashboardState.emissions.total * 1.5)} MWh`;
    document.getElementById('energy-change').textContent =
        `${dashboardState.emissions.change > 0 ? '+' : ''}${dashboardState.emissions.change}%`;

    const renewablePercentage = calculateNetworkRenewablePercentage(dashboardState.miners);
    document.getElementById('renewable-percentage').textContent = `${renewablePercentage}%`;
    const renDelta = Math.round((Math.random() * 10) - 2);
    document.getElementById('renewable-change').textContent = `${renDelta > 0 ? '+' : ''}${renDelta}%`;

    document.getElementById('total-emissions').textContent = `${dashboardState.emissions.total} tCO2e`;
    document.getElementById('emissions-change').textContent =
        `${dashboardState.emissions.change > 0 ? '+' : ''}${dashboardState.emissions.change}%`;

    document.getElementById('treasury-balance').textContent = `${dashboardState.treasury.balance} SNV`;
    document.getElementById('treasury-change').textContent =
        `${dashboardState.treasury.change > 0 ? '+' : ''}${dashboardState.treasury.change}%`;

    updateEmissionsChart(dashboardState.timeframe);
    updateTreasuryChart();
    updateHardwareChart();
    updateEnergyChart();
    updateMinersTable(dashboardState.miners, dashboardState.verifiedOnly, dashboardState.searchQuery);
    updateTreasuryAllocations();
}

function setTimeframe(tf) {
    dashboardState.timeframe = tf;
    activateTab(tf + 'Tab');
    updateEmissionsChart(tf);
}

function updateEmissionsChart(timeframe = 'daily') {
    if (!charts.emissions) return;
    const multiplier = timeframe === 'monthly' ? 30 : timeframe === 'weekly' ? 7 : 1;
    charts.emissions.data.labels = generateTimeLabels(12, timeframe);
    charts.emissions.data.datasets[0].data = dashboardState.emissions.history.map(v => Math.round(v * multiplier));
    charts.emissions.update();
}

function updateTreasuryChart() {
    if (!charts.treasury) return;
    charts.treasury.data.datasets[0].data = [
        dashboardState.treasury.recAllocation,
        dashboardState.treasury.offsetAllocation,
        dashboardState.treasury.researchAllocation,
        dashboardState.treasury.communityAllocation
    ];
    charts.treasury.update();
}

function updateHardwareChart() {
    if (!charts.hardware) return;
    charts.hardware.data.labels = Object.keys(dashboardState.hardware);
    charts.hardware.data.datasets[0].data = Object.values(dashboardState.hardware);
    charts.hardware.update();
}

function updateEnergyChart() {
    if (!charts.energy) return;
    const sources = {};
    dashboardState.miners.forEach(miner => {
        sources[miner.energySource] = (sources[miner.energySource] || 0) + 1;
    });
    charts.energy.data.labels = Object.keys(sources);
    charts.energy.data.datasets[0].data = Object.values(sources);
    charts.energy.update();
}

function createPill(text, variant) {
    const span = document.createElement('span');
    span.className = 'pill' + (variant ? ' pill--' + variant : '');
    span.textContent = text;
    return span;
}

function updateMinersTable(miners, verifiedOnly, query = '') {
    const tableBody = document.getElementById('miners-table-body');
    if (!tableBody) return;
    tableBody.replaceChildren();

    const q = query.trim().toLowerCase();
    const filtered = miners.filter(m => {
        if (verifiedOnly && m.status !== 'Verified') return false;
        if (!q) return true;
        return m.id.toLowerCase().includes(q)
            || m.hardware.toLowerCase().includes(q)
            || m.energySource.toLowerCase().includes(q)
            || m.country.toLowerCase().includes(q);
    });

    if (!filtered.length) {
        const tr = document.createElement('tr');
        const td = document.createElement('td');
        td.colSpan = 7;
        td.style.cssText = 'text-align:center;color:var(--sn-text-muted);font-family:var(--sn-font-mono);padding:1.5rem;';
        td.textContent = 'No miners match the active filter.';
        tr.appendChild(td);
        tableBody.appendChild(tr);
        return;
    }

    filtered.forEach(miner => {
        const tr = document.createElement('tr');

        const idTd = document.createElement('td');
        idTd.className = 'mono';
        idTd.textContent = miner.id;

        const hwTd = document.createElement('td');
        hwTd.textContent = miner.hardware;

        const srcTd = document.createElement('td');
        srcTd.textContent = miner.energySource + ' ';
        if (miner.renewablePercentage > 0) {
            srcTd.appendChild(createPill(miner.isREC ? 'REC' : 'Offset', miner.isREC ? 'emerald' : 'cyan'));
        }

        const renTd = document.createElement('td');
        renTd.className = 'mono';
        renTd.textContent = `${miner.renewablePercentage}%`;

        const fpTd = document.createElement('td');
        fpTd.className = 'mono';
        fpTd.textContent = `${miner.carbonFootprint} kg`;

        const stTd = document.createElement('td');
        const variant = miner.status === 'Verified' ? 'emerald' : miner.status === 'Pending' ? 'amber' : '';
        stTd.appendChild(createPill(miner.status, variant));

        const discTd = document.createElement('td');
        discTd.className = 'mono';
        discTd.textContent = `${miner.feeDiscount}%`;

        tr.append(idTd, hwTd, srcTd, renTd, fpTd, stTd, discTd);
        tableBody.appendChild(tr);
    });
}

function updateTreasuryAllocations() {
    const pairs = [
        ['rec-progress', 'rec-label', dashboardState.treasury.recAllocation],
        ['offset-progress', 'offset-label', dashboardState.treasury.offsetAllocation],
        ['research-progress', 'research-label', dashboardState.treasury.researchAllocation],
        ['community-progress', 'community-label', dashboardState.treasury.communityAllocation]
    ];
    pairs.forEach(([barId, lblId, val]) => {
        const bar = document.getElementById(barId);
        const lbl = document.getElementById(lblId);
        if (bar) { bar.style.width = `${val}%`; bar.textContent = `${val}%`; }
        if (lbl) lbl.textContent = `${val}%`;
    });
}

function calculateNetworkRenewablePercentage(miners) {
    if (!miners.length) return 0;
    let totalHashrate = 0;
    let renewableHashrate = 0;
    miners.forEach(miner => {
        const hashrate = getEstimatedHashrate(miner.hardware);
        totalHashrate += hashrate;
        renewableHashrate += hashrate * (miner.renewablePercentage / 100);
    });
    return Math.round((renewableHashrate / totalHashrate) * 100);
}

function getEstimatedHashrate(hardware) {
    const hashrates = {
        'Antminer S19 Pro': 110,
        'Antminer S19 XP': 140,
        'Whatsminer M30S++': 112,
        'Avalon A1246': 90,
        'Antminer S9': 14,
        'MicroBT M50': 126,
        'Custom ASIC': 130
    };
    return hashrates[hardware] || 50;
}

function calculateFootprint(hardware, country, renewablePercentage) {
    const efficiency = hardwareEfficiency[hardware] || 40;
    let emissionFactor = 600;
    if (emissionsFactors[country]) {
        emissionFactor = emissionsFactors[country].watttime ||
                         emissionsFactors[country].ifi2020 ||
                         emissionsFactors[country].iea2021 || 600;
    }
    const hashrate = getEstimatedHashrate(hardware);
    const dailyEnergyKWh = hashrate * efficiency * 86400 / 3600000;
    const effectiveEnergyKWh = dailyEnergyKWh * (1 - (renewablePercentage / 100));
    const dailyEmissions = effectiveEnergyKWh * emissionFactor / 1000;
    return Math.round(dailyEmissions * 10) / 10;
}

function calculateFeeDiscount(renewablePercentage, isREC, status) {
    let discount = Math.min(Math.floor(renewablePercentage / 5), 20);
    if (isREC && status === 'Verified') discount += 10;
    else if (status === 'Verified') discount += 5;
    return Math.min(discount, 30);
}

function getEnergySourceFromRenewable(renewablePercentage) {
    if (renewablePercentage === 0) {
        const nonRenewables = ['Coal', 'Natural Gas', 'Mixed Grid'];
        return nonRenewables[Math.floor(Math.random() * nonRenewables.length)];
    }
    if (renewablePercentage < 30) return 'Mixed Grid';
    if (renewablePercentage < 70) {
        const mixed = ['Mixed Renewables', 'Hydro/Solar', 'Wind/Solar'];
        return mixed[Math.floor(Math.random() * mixed.length)];
    }
    const renewables = ['Solar', 'Hydro', 'Wind', 'Geothermal'];
    return renewables[Math.floor(Math.random() * renewables.length)];
}

function generateRandomData(count, min, max) {
    return Array(count).fill().map(() => Math.floor(Math.random() * (max - min + 1)) + min);
}

function generateTimeLabels(count, timeframe = 'daily') {
    const now = new Date();
    const labels = [];
    for (let i = count - 1; i >= 0; i--) {
        const date = new Date(now);
        if (timeframe === 'monthly') date.setMonth(date.getMonth() - i);
        else if (timeframe === 'weekly') date.setDate(date.getDate() - i * 7);
        else date.setDate(date.getDate() - i);
        labels.push(
            timeframe === 'monthly'
                ? date.toLocaleDateString('en-US', { month: 'short', year: '2-digit' })
                : date.toLocaleDateString('en-US', { month: 'short', day: 'numeric' })
        );
    }
    return labels;
}

function getRandomKey(obj) {
    const keys = Object.keys(obj);
    return keys[Math.floor(Math.random() * keys.length)];
}

function manualRefresh() {
    fetchDashboardData();
}

function renderDebugPanel() {
    const debugPanel = document.getElementById('debugPanel');
    if (debugPanel) {
        debugPanel.textContent = JSON.stringify(dashboardState, null, 2);
    }
}

function toggleDebugMode(event) {
    const debugPanel = document.getElementById('debugPanel');
    if (!debugPanel) return;
    if (event.target.checked) {
        renderDebugPanel();
        debugPanel.style.display = 'block';
    } else {
        debugPanel.style.display = 'none';
    }
}

function activateTab(tabId) {
    ['dailyTab', 'weeklyTab', 'monthlyTab'].forEach(tab => {
        const el = document.getElementById(tab);
        if (el) el.classList.toggle('active', tab === tabId);
    });
}

function printTerminal(msg) {
    const out = document.getElementById('terminalOutput');
    if (!out) return;
    out.textContent = msg;
    out.classList.add('visible');
}

function runCommand(raw) {
    const cmd = raw.trim();
    if (!cmd) return;
    const [head, ...rest] = cmd.split(/\s+/);
    const arg = rest.join(' ');
    switch (head.toLowerCase()) {
        case 'help':
            printTerminal(
                'Commands:\n' +
                '  daily | weekly | monthly  Switch emissions chart cadence\n' +
                '  verified | all            Toggle verified-only miners\n' +
                '  search <query>            Filter registered miners\n' +
                '  refresh                   Refresh telemetry snapshot\n' +
                '  debug                     Toggle raw JSON state inspector\n' +
                '  theme                     Toggle dark / light mode\n' +
                '  clear                     Clear terminal output'
            );
            break;
        case 'daily':
        case 'weekly':
        case 'monthly':
            setTimeframe(head.toLowerCase());
            printTerminal(`-> Emissions chart set to ${head.toLowerCase()}`);
            break;
        case 'verified':
            dashboardState.verifiedOnly = true;
            document.getElementById('show-verified-only').checked = true;
            updateMinersTable(dashboardState.miners, true, dashboardState.searchQuery);
            printTerminal('-> Showing verified green miners only');
            break;
        case 'all':
            dashboardState.verifiedOnly = false;
            document.getElementById('show-verified-only').checked = false;
            updateMinersTable(dashboardState.miners, false, dashboardState.searchQuery);
            printTerminal('-> Showing all registered miners');
            break;
        case 'search':
            dashboardState.searchQuery = arg;
            document.getElementById('minerSearch').value = arg;
            updateMinersTable(dashboardState.miners, dashboardState.verifiedOnly, arg);
            printTerminal(arg ? `-> Filtering miners by "${arg}"` : '-> Cleared search filter');
            break;
        case 'refresh':
            manualRefresh();
            printTerminal('-> Refreshed environmental telemetry');
            break;
        case 'debug': {
            const cb = document.getElementById('debugToggle');
            if (cb) { cb.checked = !cb.checked; toggleDebugMode({ target: cb }); }
            printTerminal(`-> Debug JSON panel ${cb?.checked ? 'enabled' : 'hidden'}`);
            break;
        }
        case 'theme':
            document.getElementById('themeToggle')?.click();
            printTerminal('-> Toggled color theme');
            break;
        case 'clear': {
            const out = document.getElementById('terminalOutput');
            if (out) { out.textContent = ''; out.classList.remove('visible'); }
            break;
        }
        default:
            printTerminal(`Unknown command "${head}". Type "help" for commands.`);
    }
}
