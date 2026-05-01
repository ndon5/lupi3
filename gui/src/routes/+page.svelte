<script lang="ts">
	import { onMount } from 'svelte';

	type TransportMode = 'STOPPED' | 'PLAYING' | 'RECORDING';
	type SyncProtocol = 'MTC' | 'AbletonLink' | 'FreeRun';

	type TimecodePayload = {
		type: 'timecode';
		time: string;
		frame: number;
		rate: string;
	};

	type TransportPayload = {
		type: 'transport';
		mode: TransportMode;
		label: string;
	};

	type RecordedFileInfo = {
		filename: string;
		frame_count: number | null;
		captured_universes: number[];
	};

	type RecordedFilesPayload = {
		files: RecordedFileInfo[];
	};

	type OutputRoute = {
		target_ip: string;
		is_muted: boolean;
	};

	type LoadedFilePayload = {
		type: 'loaded_file';
		loaded_file: string | null;
		frame_count: number;
		packet_count: number;
	};

	type ConfigPayload = {
		sync_protocol: SyncProtocol;
		input_filters: Record<string, { source_ip?: string | null }>;
		output_unicast: Record<string, OutputRoute>;
		trigger_map: Record<string, string>;
		midi_input_port: string;
		midi_channel: number | null;
		record_trigger_note: number | null;
		monitor_universe: number;
		monitor_start_channel: number;
	};

	type LinkPayload = {
		type: 'link';
		bpm: number;
		beat: number;
		phase: number;
		frame: number;
		peers: number;
		playing: boolean;
	};

	type RecordingFinishedPayload = {
		type: 'recording_finished';
		filename: string;
	};

	type ArtNetSourceTelemetry = {
		source_ip: string;
		universe: number;
		last_seen_ms: number;
	};

	type TelemetryPayload = {
		type: 'telemetry';
		active_artnet_sources: ArtNetSourceTelemetry[];
		artnet_monitor_data: number[];
		midi_activity: {
			message: string;
			last_seen_ms: number;
		};
	};

	type TestConfigPayload = {
		enabled: boolean;
		target_ip: string;
		universe: number;
		start_channel: number;
		end_channel: number;
		frequency_hz: number;
	};

	type WebPayload =
		| TimecodePayload
		| TransportPayload
		| LoadedFilePayload
		| LinkPayload
		| RecordingFinishedPayload
		| TelemetryPayload;

	let timecode = $state('00:00:00:00');
	let frame = $state(0);
	let rate = $state('--');
	let status = $state<'connecting' | 'locked' | 'disconnected'>('connecting');
	let transport = $state<TransportMode>('STOPPED');
	let takes = $state<RecordedFileInfo[]>([]);
	let loadedFile = $state<string | null>(null);
	let loadedFrameCount = $state(0);
	let loadedPacketCount = $state(0);
	let triggerNoteInput = $state('');
	let triggerFileInput = $state('');
	let config = $state<ConfigPayload>({
		sync_protocol: 'MTC',
		input_filters: {},
		output_unicast: {},
		trigger_map: {},
		midi_input_port: '',
		midi_channel: null,
		record_trigger_note: null,
		monitor_universe: 0,
		monitor_start_channel: 1
	});
	let activeArtNetSources = $state<ArtNetSourceTelemetry[]>([]);
	let artnetMonitorData = $state<number[]>(Array(30).fill(0));
	let midiActivity = $state({ message: 'No MIDI activity', last_seen_ms: 0 });
	let telemetryNow = $state(Date.now());
	const midiIsActive = $derived(telemetryNow - midiActivity.last_seen_ms <= 1000);
	const monitorPixels = $derived(
		Array.from({ length: 10 }, (_, index) => {
			const offset = index * 3;
			return [
				artnetMonitorData[offset] ?? 0,
				artnetMonitorData[offset + 1] ?? 0,
				artnetMonitorData[offset + 2] ?? 0
			];
		})
	);
	let midiPorts = $state<string[]>([]);
	let midiPortsLoading = $state(false);
	let filterUniverse = $state('');
	let filterSourceIp = $state('');
	let outputUniverse = $state('');
	let outputIp = $state('');
	let lastRecording = $state<string | null>(null);
	let linkBpm = $state(120);
	let linkBeat = $state(0);
	let linkPhase = $state(0);
	let linkFrame = $state(0);
	let linkPeers = $state(0);
	let linkPlaying = $state(false);
	const linkBar = $derived(Math.floor(linkBeat / 4) + 1);
	const linkBeatInBar = $derived(Math.floor(linkBeat % 4) + 1);
	let testConfig = $state<TestConfigPayload>({
		enabled: false,
		target_ip: '255.255.255.255',
		universe: 0,
		start_channel: 1,
		end_channel: 512,
		frequency_hz: 1.0
	});
	onMount(() => {
		void refreshTransport();
		void refreshTakes();
		void refreshLoadedFile();
		void refreshConfig();
		void refreshTestMode();
		void refreshMidiPorts();

		let socket: WebSocket | null = null;
		let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
		let closing = false;

		function scheduleReconnect() {
			if (closing || reconnectTimer) return;
			reconnectTimer = setTimeout(() => {
				reconnectTimer = null;
				connectSocket();
			}, 1000);
		}

		function connectSocket() {
			const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
			socket = new WebSocket(`${protocol}//${window.location.host}/ws`);

			socket.addEventListener('open', () => {
				status = 'connecting';
			});

			socket.addEventListener('message', (event) => {
				const payload = JSON.parse(event.data) as WebPayload;

				if (payload.type === 'timecode') {
					timecode = payload.time;
					frame = payload.frame;
					rate = payload.rate;
					status = 'locked';
				}

				if (payload.type === 'transport') {
					transport = payload.mode;
					if (payload.mode !== 'RECORDING') {
						void refreshTakes();
					}
				}

				if (payload.type === 'loaded_file') {
					loadedFile = payload.loaded_file;
					loadedFrameCount = payload.frame_count;
					loadedPacketCount = payload.packet_count;
				}

				if (payload.type === 'link') {
					linkBpm = payload.bpm;
					linkBeat = payload.beat;
					linkPhase = payload.phase;
					linkFrame = payload.frame;
					linkPeers = payload.peers;
					linkPlaying = payload.playing;
				}

				if (payload.type === 'recording_finished') {
					lastRecording = payload.filename;
					void refreshTakes();
				}

				if (payload.type === 'telemetry') {
					activeArtNetSources = payload.active_artnet_sources;
					artnetMonitorData = payload.artnet_monitor_data.slice(0, 30);
					midiActivity = payload.midi_activity;
					telemetryNow = Date.now();
				}
			});

			socket.addEventListener('close', () => {
				status = 'disconnected';
				scheduleReconnect();
			});

			socket.addEventListener('error', () => {
				status = 'disconnected';
				socket?.close();
			});
		}

		connectSocket();

		return () => {
			closing = true;
			if (reconnectTimer) clearTimeout(reconnectTimer);
			socket?.close();
		};
	});

	async function refreshTransport() {
		const response = await fetch('/transport');
		if (!response.ok) return;

		const payload = (await response.json()) as TransportPayload;
		transport = payload.mode;
	}

	async function refreshTakes() {
		const response = await fetch('/api/files');
		if (!response.ok) return;

		const payload = (await response.json()) as RecordedFilesPayload;
		takes = payload.files;
	}

	async function refreshLoadedFile() {
		const response = await fetch('/api/load_file');
		if (!response.ok) return;

		const payload = (await response.json()) as LoadedFilePayload;
		loadedFile = payload.loaded_file;
		loadedFrameCount = payload.frame_count;
		loadedPacketCount = payload.packet_count;
	}

	async function refreshConfig() {
		const response = await fetch('/api/config');
		if (!response.ok) return;

		const payload = (await response.json()) as ConfigPayload;
		config = payload;
	}

	async function refreshMidiPorts() {
		midiPortsLoading = true;
		try {
			const response = await fetch('/api/midi_ports');
			if (!response.ok) return;
			midiPorts = (await response.json()) as string[];
		} finally {
			midiPortsLoading = false;
		}
	}

	async function setActiveMidiPort(port: string) {
		await saveConfig({
			...config,
			sync_protocol: config.sync_protocol,
			input_filters: { ...config.input_filters },
			output_unicast: { ...config.output_unicast },
			trigger_map: { ...config.trigger_map },
			midi_input_port: port
		});
	}

	async function setMidiChannel(channel: number | null) {
		await saveConfig({
			...config,
			sync_protocol: config.sync_protocol,
			input_filters: { ...config.input_filters },
			output_unicast: { ...config.output_unicast },
			trigger_map: { ...config.trigger_map },
			midi_channel: channel
		});
	}

	async function setRecordTriggerNote(note: number | null) {
		await saveConfig({
			...config,
			sync_protocol: config.sync_protocol,
			input_filters: { ...config.input_filters },
			output_unicast: { ...config.output_unicast },
			trigger_map: { ...config.trigger_map },
			record_trigger_note: note
		});
	}

	async function refreshTestMode() {
		const response = await fetch('/api/test_mode');
		if (!response.ok) return;

		testConfig = (await response.json()) as TestConfigPayload;
	}

	async function saveTestMode(next: TestConfigPayload) {
		const response = await fetch('/api/test_mode', {
			method: 'POST',
			headers: { 'content-type': 'application/json' },
			body: JSON.stringify(next)
		});

		if (!response.ok) return;

		testConfig = (await response.json()) as TestConfigPayload;
	}

	async function commitTestConfig() {
		await saveTestMode({ ...testConfig });
	}

	async function toggleTestEnabled() {
		await saveTestMode({ ...testConfig, enabled: !testConfig.enabled });
	}

	async function saveConfig(nextConfig: ConfigPayload) {
		const response = await fetch('/api/config', {
			method: 'POST',
			headers: { 'content-type': 'application/json' },
			body: JSON.stringify(nextConfig)
		});

		if (!response.ok) return;

		const payload = (await response.json()) as ConfigPayload;
		config = payload;
	}

	async function addTriggerMapping() {
		const note = Number(triggerNoteInput);
		if (!Number.isInteger(note) || note < 0 || note > 127) return;
		if (!triggerFileInput) return;

		await saveConfig({
			...config,
			sync_protocol: config.sync_protocol,
			input_filters: { ...config.input_filters },
			output_unicast: { ...config.output_unicast },
			trigger_map: { ...config.trigger_map, [String(note)]: triggerFileInput }
		});
		triggerNoteInput = '';
		triggerFileInput = '';
	}

	async function removeTriggerMapping(note: string) {
		const next = { ...config.trigger_map };
		delete next[note];

		await saveConfig({
			...config,
			sync_protocol: config.sync_protocol,
			input_filters: { ...config.input_filters },
			output_unicast: { ...config.output_unicast },
			trigger_map: next
		});
	}

	async function addInputFilter() {
		const universe = Number(filterUniverse);
		if (!Number.isInteger(universe) || universe < 0 || universe > 65535) return;

		await saveConfig({
			...config,
			sync_protocol: config.sync_protocol,
			input_filters: {
				...config.input_filters,
				[String(universe)]: { source_ip: filterSourceIp.trim() || null }
			},
			output_unicast: { ...config.output_unicast },
			trigger_map: { ...config.trigger_map }
		});
		filterUniverse = '';
		filterSourceIp = '';
	}

	async function removeInputFilter(universe: string) {
		const nextFilters = { ...config.input_filters };
		delete nextFilters[universe];

		await saveConfig({
			...config,
			sync_protocol: config.sync_protocol,
			input_filters: nextFilters,
			output_unicast: { ...config.output_unicast },
			trigger_map: { ...config.trigger_map }
		});
	}

	async function addOutputTarget() {
		const universe = Number(outputUniverse);
		if (!Number.isInteger(universe) || universe < 0 || universe > 65535 || !outputIp.trim()) return;

		await saveConfig({
			...config,
			sync_protocol: config.sync_protocol,
			input_filters: { ...config.input_filters },
			output_unicast: {
				...config.output_unicast,
				[String(universe)]: { target_ip: outputIp.trim(), is_muted: false }
			},
			trigger_map: { ...config.trigger_map }
		});
		outputUniverse = '';
		outputIp = '';
	}

	async function toggleOutputMute(universe: string) {
		const route = config.output_unicast[universe];
		if (!route) return;

		await saveConfig({
			...config,
			sync_protocol: config.sync_protocol,
			input_filters: { ...config.input_filters },
			output_unicast: {
				...config.output_unicast,
				[universe]: { ...route, is_muted: !route.is_muted }
			},
			trigger_map: { ...config.trigger_map }
		});
	}

	async function removeOutputTarget(universe: string) {
		const nextOutput = { ...config.output_unicast };
		delete nextOutput[universe];

		await saveConfig({
			...config,
			sync_protocol: config.sync_protocol,
			input_filters: { ...config.input_filters },
			output_unicast: nextOutput,
			trigger_map: { ...config.trigger_map }
		});
	}

	async function setSyncProtocol(syncMode: SyncProtocol) {
		await saveConfig({
			...config,
			sync_protocol: syncMode,
			input_filters: { ...config.input_filters },
			output_unicast: { ...config.output_unicast },
			trigger_map: { ...config.trigger_map }
		});
	}

	async function addDiscoveredInput(source: ArtNetSourceTelemetry) {
		await saveConfig({
			...config,
			sync_protocol: config.sync_protocol,
			input_filters: {
				...config.input_filters,
				[String(source.universe)]: { source_ip: source.source_ip }
			},
			output_unicast: { ...config.output_unicast },
			trigger_map: { ...config.trigger_map }
		});
	}

	async function setMonitorWindow(universe: number, startChannel: number) {
		if (
			!Number.isInteger(universe) ||
			universe < 0 ||
			universe > 65535 ||
			!Number.isInteger(startChannel) ||
			startChannel < 1 ||
			startChannel > 512
		) {
			return;
		}

		await saveConfig({
			...config,
			sync_protocol: config.sync_protocol,
			input_filters: { ...config.input_filters },
			output_unicast: { ...config.output_unicast },
			trigger_map: { ...config.trigger_map },
			monitor_universe: universe,
			monitor_start_channel: startChannel
		});
	}

	async function renameTake(filename: string) {
		const nextName = window.prompt('Rename take', filename);
		if (!nextName || nextName === filename) return;

		const response = await fetch('/api/rename_file', {
			method: 'POST',
			headers: { 'content-type': 'application/json' },
			body: JSON.stringify({ from: filename, to: nextName })
		});

		if (!response.ok) return;

		const payload = (await response.json()) as RecordedFilesPayload;
		takes = payload.files;
		await refreshLoadedFile();
		await refreshConfig();
	}

	async function loadTake(filename: string) {
		const response = await fetch('/api/load_file', {
			method: 'POST',
			headers: { 'content-type': 'application/json' },
			body: JSON.stringify({ filename })
		});

		if (!response.ok) return;

		const payload = (await response.json()) as LoadedFilePayload;
		loadedFile = payload.loaded_file;
		loadedFrameCount = payload.frame_count;
		loadedPacketCount = payload.packet_count;
	}

	async function setTransport(mode: TransportMode) {
		const response = await fetch('/transport', {
			method: 'POST',
			headers: { 'content-type': 'application/json' },
			body: JSON.stringify({ mode })
		});

		if (!response.ok) return;

		const payload = (await response.json()) as TransportPayload;
		transport = payload.mode;

		if (payload.mode !== 'RECORDING') {
			await refreshTakes();
		}
	}

	function transportButtonClass(mode: TransportMode) {
		const active = transport === mode;
		const base =
			'h-16 border px-6 font-mono text-lg font-black tracking-normal transition-colors focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2';

		if (mode === 'RECORDING') {
			return [
				base,
				active
					? 'border-red-400 bg-red-600 text-white shadow-[0_0_24px_rgba(239,68,68,0.45)]'
					: 'border-red-950 bg-neutral-950 text-red-300 hover:border-red-500 hover:bg-red-950/60'
			];
		}

		if (mode === 'PLAYING') {
			return [
				base,
				active
					? 'border-emerald-300 bg-emerald-500 text-neutral-950 shadow-[0_0_24px_rgba(52,211,153,0.35)]'
					: 'border-neutral-700 bg-neutral-950 text-emerald-300 hover:border-emerald-500 hover:bg-emerald-950/50'
			];
		}

		return [
			base,
			active
				? 'border-neutral-200 bg-neutral-100 text-neutral-950'
				: 'border-neutral-700 bg-neutral-950 text-neutral-300 hover:border-neutral-400 hover:bg-neutral-900'
		];
	}

	function activityDotClass(active: boolean) {
		return [
			'h-2.5 w-2.5 shrink-0 rounded-full',
			active ? 'bg-emerald-400 shadow-[0_0_12px_rgba(52,211,153,0.9)]' : 'bg-neutral-700'
		];
	}

	function artnetInputIsActive(universe: string, sourceIp?: string | null) {
		const numericUniverse = Number(universe);
		return activeArtNetSources.some((source) => {
			const sourceMatches = !sourceIp || source.source_ip === sourceIp;
			return (
				source.universe === numericUniverse &&
				sourceMatches &&
				telemetryNow - source.last_seen_ms <= 1000
			);
		});
	}

	function discoveredAlreadyFiltered(source: ArtNetSourceTelemetry) {
		const filter = config.input_filters[String(source.universe)];
		if (!filter) return false;
		return !filter.source_ip || filter.source_ip === source.source_ip;
	}

	function formatUniverses(universes: number[]) {
		return universes.length ? universes.join(', ') : 'unknown';
	}
</script>

<svelte:head>
	<title>LUPI-3 Show Control</title>
</svelte:head>

<main class="min-h-screen bg-neutral-950 text-neutral-100">
	<section class="flex min-h-screen flex-col">
		<header
			class="flex h-16 shrink-0 items-center justify-between border-b border-neutral-800 bg-neutral-950 px-6"
		>
			<div class="flex items-center gap-3">
				<div class="h-3 w-3 rounded-full bg-cyan-400 shadow-[0_0_18px_rgba(34,211,238,0.9)]"></div>
				<div>
					<p class="text-xs font-semibold uppercase tracking-[0.24em] text-neutral-500">LUPI-3</p>
					<h1 class="text-sm font-semibold text-neutral-200">Show Control Sampler</h1>
				</div>
			</div>

			<div class="flex items-center gap-3 text-xs font-semibold uppercase tracking-[0.18em]">
				<span
					class={[
						'h-2.5 w-2.5 rounded-full',
						status === 'locked'
							? 'bg-emerald-400 shadow-[0_0_14px_rgba(52,211,153,0.9)]'
							: status === 'connecting'
								? 'bg-amber-400 shadow-[0_0_14px_rgba(251,191,36,0.8)]'
								: 'bg-red-500 shadow-[0_0_14px_rgba(239,68,68,0.8)]'
					]}
				></span>
				<span class="text-neutral-300">{status}</span>
			</div>
		</header>

		<div class="flex flex-1 items-center justify-center px-6 py-8">
			<div class="w-full max-w-6xl">
				<div class="mb-5 grid grid-cols-3 gap-3">
					<button class={transportButtonClass('STOPPED')} onclick={() => setTransport('STOPPED')}>
						STOP
					</button>
					<button class={transportButtonClass('PLAYING')} onclick={() => setTransport('PLAYING')}>
						PLAY
					</button>
					<button class={transportButtonClass('RECORDING')} onclick={() => setTransport('RECORDING')}>
						RECORD
					</button>
				</div>

				<div class="mb-5 flex flex-col gap-3 border border-neutral-800 bg-neutral-950 p-4 md:flex-row md:items-center md:justify-between">
					<div>
						<p class="text-xs uppercase tracking-[0.18em] text-neutral-500">Clock Source</p>
						<p class="mt-1 font-mono text-sm text-neutral-400">
							{#if config.sync_protocol === 'AbletonLink'}
								{linkBpm.toFixed(1)} BPM / Bar {linkBar} : Beat {linkBeatInBar} / peers {linkPeers}
								/ {linkPlaying ? 'playing' : 'stopped'}
							{:else if config.sync_protocol === 'MTC'}
								Relative MTC trigger playback
							{:else}
								Free-run trigger playback
							{/if}
						</p>
					</div>
					<select
						class="h-11 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none transition-colors focus:border-cyan-400"
						value={config.sync_protocol}
						onchange={(event) => setSyncProtocol((event.currentTarget as HTMLSelectElement).value as SyncProtocol)}
					>
						<option value="MTC">MTC</option>
						<option value="AbletonLink">Ableton Link</option>
						<option value="FreeRun">Free Run</option>
					</select>
				</div>

				<div class="mb-5 flex flex-col gap-3 border border-neutral-800 bg-neutral-950 p-4 md:flex-row md:items-center md:justify-between">
					<div class="min-w-0">
						<p class="text-xs uppercase tracking-[0.18em] text-neutral-500">MIDI Input Port</p>
						<p class="mt-1 flex min-w-0 items-center gap-2 truncate font-mono text-sm text-neutral-400">
							<span class={activityDotClass(midiIsActive)}></span>
							{#if config.sync_protocol === 'AbletonLink'}
								<span class="text-cyan-200">Ableton Link clock active</span>
								<span class="text-neutral-600"> · </span>
							{:else}
								Active: <span class="text-cyan-200">{config.midi_input_port || 'none'}</span>
								<span class="text-neutral-600"> · </span>
							{/if}
							Channel:
							<span class="text-cyan-200">{config.midi_channel ?? 'omni'}</span>
						</p>
						<textarea
							readonly
							class="mt-3 h-10 w-full resize-none border border-neutral-800 bg-black px-3 py-2 font-mono text-xs text-neutral-300 outline-none"
							value={midiActivity.message}
						></textarea>
					</div>
					<div class="flex flex-wrap items-center gap-2">
						{#if config.sync_protocol !== 'AbletonLink'}
							<select
								class="h-11 min-w-[16rem] border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none transition-colors focus:border-cyan-400"
								value={config.midi_input_port}
								onchange={(event) => {
									const value = (event.currentTarget as HTMLSelectElement).value;
									void setActiveMidiPort(value);
								}}
							>
								<option value="">— none —</option>
								{#if config.midi_input_port && !midiPorts.includes(config.midi_input_port)}
									<option value={config.midi_input_port}>{config.midi_input_port} (offline)</option>
								{/if}
								{#each midiPorts as port}
									<option value={port}>{port}</option>
								{/each}
							</select>
						{/if}
						<select
							class="h-11 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none transition-colors focus:border-cyan-400"
							value={config.midi_channel === null ? '' : String(config.midi_channel)}
							onchange={(event) => {
								const value = (event.currentTarget as HTMLSelectElement).value;
								void setMidiChannel(value === '' ? null : Number(value));
							}}
						>
							<option value="">Omni</option>
							{#each Array.from({ length: 16 }, (_, i) => i + 1) as ch}
								<option value={String(ch)}>Ch {ch}</option>
							{/each}
						</select>
						{#if config.sync_protocol !== 'AbletonLink'}
							<button
								class="h-11 border border-neutral-700 px-3 font-mono text-xs font-semibold uppercase tracking-[0.16em] text-neutral-300 transition-colors hover:border-cyan-400 hover:text-cyan-200 disabled:opacity-50"
								disabled={midiPortsLoading}
								onclick={() => refreshMidiPorts()}
							>
								{midiPortsLoading ? '…' : 'Refresh Ports'}
							</button>
						{/if}
					</div>
				</div>

				<div class="border-y border-neutral-800 bg-black px-4 py-12 shadow-2xl shadow-cyan-950/30">
					<div
						class="text-center font-mono text-[clamp(3.4rem,13vw,11rem)] font-black leading-none text-cyan-200 tabular-nums tracking-normal drop-shadow-[0_0_26px_rgba(103,232,249,0.45)]"
					>
						{timecode}
					</div>
				</div>

				<div class="grid grid-cols-2 border-b border-neutral-800 bg-neutral-900/70 md:grid-cols-5">
					<div class="border-r border-neutral-800 p-5">
						<p class="text-xs uppercase tracking-[0.18em] text-neutral-500">Transport</p>
						<p
							class={[
								'mt-2 font-mono text-2xl font-bold tabular-nums',
								transport === 'RECORDING'
									? 'text-red-300'
									: transport === 'PLAYING'
										? 'text-emerald-300'
										: 'text-neutral-100'
							]}
						>
							{transport}
						</p>
					</div>
					<div class="border-r border-neutral-800 p-5">
						<p class="text-xs uppercase tracking-[0.18em] text-neutral-500">Frame</p>
						<p class="mt-2 font-mono text-2xl font-bold tabular-nums text-neutral-100">{frame}</p>
					</div>
					<div class="border-r border-neutral-800 p-5">
						<p class="text-xs uppercase tracking-[0.18em] text-neutral-500">Rate</p>
						<p class="mt-2 font-mono text-2xl font-bold tabular-nums text-neutral-100">{rate}</p>
					</div>
					<div class="border-r border-neutral-800 p-5">
						<p class="text-xs uppercase tracking-[0.18em] text-neutral-500">Source</p>
						<p class="mt-2 font-mono text-2xl font-bold text-neutral-100">
							{config.sync_protocol === 'AbletonLink' ? 'LINK' : config.sync_protocol === 'MTC' ? 'ALSA' : 'FREE'}
						</p>
					</div>
					<div class="p-5">
						<p class="text-xs uppercase tracking-[0.18em] text-neutral-500">
							{config.sync_protocol === 'AbletonLink' ? 'Link Frame' : 'DMX'}
						</p>
						<p class="mt-2 font-mono text-2xl font-bold text-neutral-100">
							{config.sync_protocol === 'AbletonLink' ? linkFrame : lastRecording ?? '6454'}
						</p>
					</div>
				</div>

				<div class="mt-5 grid grid-cols-1 gap-px border border-neutral-800 bg-neutral-900 md:grid-cols-2">
					<div class="bg-neutral-950 p-5">
						<div class="flex items-center justify-between">
							<h2 class="text-xs font-semibold uppercase tracking-[0.2em] text-neutral-400">
								Discovered Art-Net Streams
							</h2>
							<span class="font-mono text-xs text-neutral-600">{activeArtNetSources.length}</span>
						</div>

						<div class="mt-4 max-h-52 overflow-y-auto border border-neutral-900">
							{#if activeArtNetSources.length === 0}
								<div class="px-3 py-4 font-mono text-sm text-neutral-500">No Art-Net detected.</div>
							{:else}
								{#each activeArtNetSources as source}
									<div class="flex items-center justify-between border-b border-neutral-900 px-3 py-2 font-mono text-sm">
										<span class="flex items-center gap-2 text-neutral-200">
											<span class={activityDotClass(telemetryNow - source.last_seen_ms <= 1000)}></span>
											U {source.universe}
										</span>
										<span class="text-neutral-500">{source.source_ip}</span>
										<button
											class="border border-neutral-700 px-2 py-1 text-[0.65rem] uppercase tracking-[0.14em] text-neutral-300 hover:border-cyan-400 hover:text-cyan-200 disabled:opacity-30"
											disabled={discoveredAlreadyFiltered(source)}
											onclick={() => addDiscoveredInput(source)}
										>
											{discoveredAlreadyFiltered(source) ? 'Added' : 'Add as Input'}
										</button>
									</div>
								{/each}
							{/if}
						</div>
					</div>

					<div class="bg-neutral-950 p-5">
						<div class="flex items-center justify-between">
							<h2 class="text-xs font-semibold uppercase tracking-[0.2em] text-neutral-400">
								Pixel Window
							</h2>
							<span class="font-mono text-xs text-neutral-600">
								U {config.monitor_universe} / Ch {config.monitor_start_channel}
							</span>
						</div>

						<div class="mt-4 grid grid-cols-2 gap-3 md:grid-cols-[1fr_1fr_auto]">
							<input
								type="number"
								min="0"
								max="65535"
								class="h-10 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-cyan-400"
								value={config.monitor_universe}
								onchange={(event) =>
									setMonitorWindow(
										Number((event.currentTarget as HTMLInputElement).value),
										config.monitor_start_channel
									)}
							/>
							<input
								type="number"
								min="1"
								max="512"
								class="h-10 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-cyan-400"
								value={config.monitor_start_channel}
								onchange={(event) =>
									setMonitorWindow(
										config.monitor_universe,
										Number((event.currentTarget as HTMLInputElement).value)
									)}
							/>
							<div class="hidden items-center font-mono text-[0.65rem] uppercase tracking-[0.16em] text-neutral-600 md:flex">
								30 ch
							</div>
						</div>

						<div class="mt-4 grid grid-cols-5 gap-2">
							{#each monitorPixels as pixel, index}
								<div class="border border-neutral-800 bg-black p-1.5">
									<div
										class="aspect-square w-full rounded-md border border-neutral-700 shadow-inner shadow-black"
										style={`background: rgb(${pixel[0]}, ${pixel[1]}, ${pixel[2]})`}
									></div>
									<div class="mt-1 text-center font-mono text-[0.62rem] text-neutral-500">
										{index + 1}: {pixel[0]},{pixel[1]},{pixel[2]}
									</div>
								</div>
							{/each}
						</div>
					</div>
				</div>

				<div class="mt-5 border border-neutral-800 bg-neutral-950">
					<div class="flex h-12 items-center justify-between border-b border-neutral-800 px-5">
						<div>
							<h2 class="text-xs font-semibold uppercase tracking-[0.2em] text-neutral-400">
								Recorded Takes
							</h2>
							<p class="mt-1 font-mono text-xs text-neutral-600">
								Loaded: <span class="text-cyan-200">{loadedFile ?? 'None'}</span>
								{#if loadedFile}
									<span class="text-neutral-700"> / </span>{loadedFrameCount} frames
									<span class="text-neutral-700"> / </span>{loadedPacketCount} packets
								{/if}
							</p>
						</div>
						<button
							class="border border-neutral-700 px-3 py-1.5 text-xs font-semibold uppercase tracking-[0.16em] text-neutral-300 transition-colors hover:border-cyan-400 hover:text-cyan-200"
							onclick={() => refreshTakes()}
						>
							Refresh
						</button>
					</div>

					{#if takes.length === 0}
						<div class="px-5 py-6 font-mono text-sm text-neutral-500">No takes recorded.</div>
					{:else}
						<div class="max-h-44 overflow-y-auto">
							{#each takes as take}
								<div
									class={[
										'flex w-full items-center justify-between border-b border-neutral-900 px-5 py-3 text-left font-mono text-sm transition-colors',
										loadedFile === take.filename
											? 'bg-cyan-950/40 text-cyan-100'
											: 'text-neutral-200 hover:bg-neutral-900'
									]}
								>
									<button class="min-w-0 flex-1 text-left" onclick={() => loadTake(take.filename)}>
										<span class="block truncate">{take.filename}</span>
										<span class="mt-1 block text-[0.65rem] uppercase tracking-[0.12em] text-neutral-600">
											{take.frame_count ?? 'unknown'} frames / U {formatUniverses(take.captured_universes)}
										</span>
									</button>
									<span class="flex items-center gap-3">
										<span class={loadedFile === take.filename ? 'text-cyan-300' : 'text-neutral-600'}>
											{loadedFile === take.filename ? 'LOADED' : 'ART'}
										</span>
										<button
											class="border border-neutral-700 px-2 py-1 text-[0.65rem] uppercase tracking-[0.14em] text-neutral-400 hover:border-cyan-400 hover:text-cyan-200"
											onclick={() => renameTake(take.filename)}
										>
											Rename
										</button>
									</span>
								</div>
							{/each}
						</div>
					{/if}
				</div>

				<div class="mt-5 border border-neutral-800 bg-neutral-950">
					<div class="border-b border-neutral-800 px-5 py-4">
						<h2 class="text-xs font-semibold uppercase tracking-[0.2em] text-neutral-400">
							Settings / Matrix
						</h2>
						<p class="mt-1 font-mono text-xs text-neutral-600">
							Universe input filters and unicast playback targets persist in config.json.
						</p>
					</div>

					<div class="grid grid-cols-1 gap-px bg-neutral-900 md:grid-cols-2">
						<div class="bg-neutral-950 p-5">
							<h3 class="text-xs font-semibold uppercase tracking-[0.18em] text-neutral-500">
								Input Filters
							</h3>
							<div class="mt-4 grid grid-cols-[1fr_1.4fr_auto] gap-2">
								<input
									class="h-10 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-cyan-400"
									placeholder="Universe"
									bind:value={filterUniverse}
								/>
								<input
									class="h-10 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-cyan-400"
									placeholder="Source IP optional"
									bind:value={filterSourceIp}
								/>
								<button
									class="h-10 border border-neutral-700 px-3 text-xs font-bold uppercase tracking-[0.14em] text-neutral-200 hover:border-cyan-400 hover:text-cyan-200"
									onclick={() => addInputFilter()}
								>
									Add
								</button>
							</div>

							<div class="mt-4 max-h-44 overflow-y-auto border border-neutral-900">
								{#each Object.entries(config.input_filters) as [universe, filter]}
									<div class="flex items-center justify-between border-b border-neutral-900 px-3 py-2 font-mono text-sm">
										<span class="flex items-center gap-2 text-neutral-200">
											<span class={activityDotClass(artnetInputIsActive(universe, filter.source_ip))}></span>
											U {universe}
										</span>
										<span class="text-neutral-500">{filter.source_ip ?? 'any source'}</span>
										<button class="text-red-300" onclick={() => removeInputFilter(universe)}>
											Remove
										</button>
									</div>
								{/each}
							</div>
						</div>

						<div class="bg-neutral-950 p-5">
							<h3 class="text-xs font-semibold uppercase tracking-[0.18em] text-neutral-500">
								Output Unicast
							</h3>
							<div class="mt-4 grid grid-cols-[1fr_1.4fr_auto] gap-2">
								<input
									class="h-10 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-cyan-400"
									placeholder="Universe"
									bind:value={outputUniverse}
								/>
								<input
									class="h-10 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-cyan-400"
									placeholder="Target IP"
									bind:value={outputIp}
								/>
								<button
									class="h-10 border border-neutral-700 px-3 text-xs font-bold uppercase tracking-[0.14em] text-neutral-200 hover:border-cyan-400 hover:text-cyan-200"
									onclick={() => addOutputTarget()}
								>
									Add
								</button>
							</div>

							<div class="mt-4 max-h-44 overflow-y-auto border border-neutral-900">
								{#each Object.entries(config.output_unicast) as [universe, route]}
									<div class="flex items-center justify-between border-b border-neutral-900 px-3 py-2 font-mono text-sm">
										<span class="text-neutral-200">U {universe}</span>
										<span class="text-neutral-500">{route.target_ip}</span>
										<span class="flex items-center gap-3">
											<label class="flex items-center gap-2 text-[0.65rem] uppercase tracking-[0.14em] text-neutral-400">
												<input
													type="checkbox"
													checked={route.is_muted}
													onchange={() => toggleOutputMute(universe)}
													class="accent-red-500"
												/>
												Mute
											</label>
											<button class="text-red-300" onclick={() => removeOutputTarget(universe)}>
												Remove
											</button>
										</span>
									</div>
								{/each}
							</div>
						</div>
					</div>
				</div>

				<div class="mt-5 border border-neutral-800 bg-neutral-950">
					<div class="flex h-12 items-center justify-between border-b border-neutral-800 px-5">
						<div>
							<h2 class="text-xs font-semibold uppercase tracking-[0.2em] text-neutral-400">
								Trigger Map
							</h2>
							<p class="mt-1 font-mono text-xs text-neutral-600">
								Note (0–126) → take. Note 127 stops. Record-trigger arms recording.
							</p>
						</div>
						<div class="font-mono text-xs text-neutral-500">
							Currently Loaded:
							<span class="text-cyan-200">{loadedFile ?? 'None'}</span>
						</div>
					</div>

					<div class="grid grid-cols-[8rem_1fr_auto] items-center gap-2 border-b border-neutral-900 bg-red-950/10 px-5 py-3">
						<div class="font-mono text-[0.65rem] uppercase tracking-[0.18em] text-red-300">
							Record Trigger
						</div>
						<input
							type="number"
							min="0"
							max="126"
							placeholder="Note (unset)"
							class="h-10 w-32 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-red-400"
							value={config.record_trigger_note ?? ''}
							onchange={(event) => {
								const value = (event.currentTarget as HTMLInputElement).value;
								void setRecordTriggerNote(value === '' ? null : Number(value));
							}}
						/>
						<button
							class="h-10 border border-neutral-700 px-3 font-mono text-[0.65rem] font-bold uppercase tracking-[0.16em] text-red-300 hover:border-red-500 disabled:opacity-30"
							disabled={config.record_trigger_note === null}
							onclick={() => setRecordTriggerNote(null)}
						>
							Clear
						</button>
					</div>

					<div class="grid grid-cols-[5rem_1fr_auto] gap-2 border-b border-neutral-900 px-5 py-4">
						<input
							type="number"
							min="0"
							max="126"
							placeholder="Note"
							class="h-10 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-cyan-400"
							bind:value={triggerNoteInput}
						/>
						<select
							class="h-10 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-cyan-400"
							bind:value={triggerFileInput}
						>
							<option value="">— select take —</option>
							{#each takes as take}
								<option value={take.filename}>{take.filename}</option>
							{/each}
						</select>
						<button
							class="h-10 border border-neutral-700 px-3 font-mono text-xs font-bold uppercase tracking-[0.14em] text-neutral-200 hover:border-cyan-400 hover:text-cyan-200"
							onclick={() => addTriggerMapping()}
						>
							Map
						</button>
					</div>

					{#if Object.keys(config.trigger_map).length === 0}
						<div class="px-5 py-6 font-mono text-sm text-neutral-500">No triggers mapped.</div>
					{:else}
						<div class="max-h-64 overflow-y-auto">
							{#each Object.entries(config.trigger_map).sort((a, b) => Number(a[0]) - Number(b[0])) as [note, filename]}
								<div
									class="flex items-center justify-between border-b border-neutral-900 px-5 py-3 font-mono text-sm"
								>
									<div class="flex items-center gap-4">
										<span class="w-20 text-neutral-500">Note {note}</span>
										<span class="text-neutral-100">{filename}</span>
									</div>
									<button
										class="border border-neutral-800 px-2 py-1 text-[0.65rem] uppercase tracking-[0.14em] text-red-300 hover:border-red-500"
										onclick={() => removeTriggerMapping(note)}
									>
										Remove
									</button>
								</div>
							{/each}
						</div>
					{/if}
				</div>

				<div class="mt-5 border border-neutral-800 bg-neutral-950">
					<div class="flex h-12 items-center justify-between border-b border-neutral-800 px-5">
						<div>
							<h2 class="text-xs font-semibold uppercase tracking-[0.2em] text-neutral-400">
								Diagnostics / Tester
							</h2>
							<p class="mt-1 font-mono text-xs text-neutral-600">
								Standalone Art-Net LFO. Fires independent of MTC/Link transport.
							</p>
						</div>
						<span
							class={[
								'font-mono text-xs uppercase tracking-[0.18em]',
								testConfig.enabled ? 'text-red-300' : 'text-neutral-600'
							]}
						>
							{testConfig.enabled ? 'ACTIVE' : 'IDLE'}
						</span>
					</div>

					<div class="grid grid-cols-1 gap-px bg-neutral-900 md:grid-cols-2">
						<div class="bg-neutral-950 p-5">
							<h3 class="text-xs font-semibold uppercase tracking-[0.18em] text-neutral-500">
								Target
							</h3>
							<div class="mt-4 flex flex-col gap-3">
								<label class="flex flex-col gap-1 text-[0.65rem] uppercase tracking-[0.16em] text-neutral-500">
									Target IP
									<input
										class="h-10 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-cyan-400"
										value={testConfig.target_ip}
										onchange={(event) =>
											saveTestMode({
												...testConfig,
												target_ip: (event.currentTarget as HTMLInputElement).value.trim()
											})}
									/>
								</label>
								<label class="flex flex-col gap-1 text-[0.65rem] uppercase tracking-[0.16em] text-neutral-500">
									Universe
									<input
										type="number"
										min="0"
										max="65535"
										class="h-10 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-cyan-400"
										value={testConfig.universe}
										onchange={(event) =>
											saveTestMode({
												...testConfig,
												universe: Number((event.currentTarget as HTMLInputElement).value)
											})}
									/>
								</label>
								<div class="grid grid-cols-2 gap-3">
									<label class="flex flex-col gap-1 text-[0.65rem] uppercase tracking-[0.16em] text-neutral-500">
										Start Channel
										<input
											type="number"
											min="1"
											max="512"
											class="h-10 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-cyan-400"
											value={testConfig.start_channel}
											onchange={(event) =>
												saveTestMode({
													...testConfig,
													start_channel: Number((event.currentTarget as HTMLInputElement).value)
												})}
										/>
									</label>
									<label class="flex flex-col gap-1 text-[0.65rem] uppercase tracking-[0.16em] text-neutral-500">
										End Channel
										<input
											type="number"
											min="1"
											max="512"
											class="h-10 border border-neutral-700 bg-black px-3 font-mono text-sm text-neutral-100 outline-none focus:border-cyan-400"
											value={testConfig.end_channel}
											onchange={(event) =>
												saveTestMode({
													...testConfig,
													end_channel: Number((event.currentTarget as HTMLInputElement).value)
												})}
										/>
									</label>
								</div>
							</div>
						</div>

						<div class="bg-neutral-950 p-5">
							<h3 class="text-xs font-semibold uppercase tracking-[0.18em] text-neutral-500">
								LFO
							</h3>
							<div class="mt-4 flex flex-col gap-3">
								<div class="flex items-center justify-between font-mono text-xs">
									<span class="uppercase tracking-[0.14em] text-neutral-500">Speed</span>
									<span class="text-cyan-200">{testConfig.frequency_hz.toFixed(2)} Hz</span>
								</div>
								<input
									type="range"
									min="0.1"
									max="5"
									step="0.1"
									value={testConfig.frequency_hz}
									oninput={(event) =>
										(testConfig.frequency_hz = Number(
											(event.currentTarget as HTMLInputElement).value
										))}
									onchange={() => commitTestConfig()}
									class="accent-cyan-400"
								/>
								<p class="font-mono text-[0.65rem] uppercase tracking-[0.14em] text-neutral-600">
									Sine wave, 22 ms tick. Range 0.1 – 5.0 Hz.
								</p>
							</div>
						</div>
					</div>

					<div class="border-t border-neutral-800 p-5">
						<button
							class={[
								'h-20 w-full border px-6 font-mono text-2xl font-black uppercase tracking-[0.22em] transition-colors focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2',
								testConfig.enabled
									? 'border-red-400 bg-red-600 text-white shadow-[0_0_28px_rgba(239,68,68,0.55)]'
									: 'border-neutral-700 bg-neutral-950 text-red-300 hover:border-red-500 hover:bg-red-950/60'
							]}
							onclick={() => toggleTestEnabled()}
						>
							{testConfig.enabled ? 'Disable Test' : 'Enable Test'}
						</button>
					</div>
				</div>
			</div>
		</div>
	</section>
</main>
