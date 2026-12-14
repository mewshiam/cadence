import type { EventBus } from './events.js';
import type { RuntimeStore } from './storage/runtime.js';
import {
	DEFAULT_SETTINGS,
	ENV_SETTING_MAP,
	SETTINGS_SCHEMA,
	validateSettingValue,
} from '@cadence/shared';
import type { Settings } from '@cadence/shared';
import { logger } from './logger.js';

export interface SettingsChange {
	section: keyof Settings;
	key: string;
	value: unknown;
	/** True when applying this value needs a TS3 reconnect. */
	requiresReconnect: boolean;
}

/**
 * Layered configuration: defaults → environment seed → persisted settings.
 * Environment variables seed initial values when no persisted override exists
 * and do not pin fields read-only, so dashboard edits always remain enabled
 * and persist across restarts (unless CADENCE_ENV_PIN=true is set).
 */
export class ConfigManager {
	private data: Settings;
	private envPinned = new Set<string>();
	private readonly log = logger.component('config');

	constructor(
		private store: RuntimeStore,
		private events: EventBus,
		env: Record<string, string | undefined> = process.env,
	) {
		this.data = structuredClone(DEFAULT_SETTINGS);
		const pinFromEnv = env.CADENCE_ENV_PIN === '1' || env.CADENCE_ENV_PIN?.toLowerCase() === 'true';

		// Layer 2: environment (seeds initial values; pins only if CADENCE_ENV_PIN=true).
		for (const [envName, { section, key, type }] of Object.entries(ENV_SETTING_MAP)) {
			const raw = env[envName];
			if (raw === undefined || raw === '') continue;
			let value: unknown;
			if (type === 'number') value = Number(raw);
			else if (type === 'boolean') value = raw === '1' || raw.toLowerCase() === 'true';
			else value = raw;
			if (validateSettingValue(section, key, value) !== null) {
				this.log.warn(`Ignoring invalid env ${envName}=${raw}`);
				continue;
			}
			// eslint-disable-next-line @typescript-eslint/no-explicit-any
			(this.data as any)[section][key] = value;
			if (pinFromEnv) {
				this.envPinned.add(`${section}.${key}`);
			}
		}

		// Layer 3: persisted values (override env seeds unless pinned).
		for (const section of SETTINGS_SCHEMA) {
			const persisted = store.getSetting(`section:${section.id}`);
			if (persisted && typeof persisted === 'object') {
				for (const [key, value] of Object.entries(persisted as Record<string, unknown>)) {
					if (this.envPinned.has(`${section.id}.${key}`)) continue;
					// eslint-disable-next-line @typescript-eslint/no-explicit-any
					(this.data as any)[section.id][key] = value;
				}
			}
		}
	}

	/** The effective settings (frozen view; mutations go through setValues). */
	get(): Readonly<Settings> {
		return this.data;
	}

	/** Field paths currently pinned by environment variables. */
	getEnvPinned(): string[] {
		return [...this.envPinned];
	}

	/**
	 * Validate and persist a partial section update. Throws on validation
	 * errors (with the first message) or when a read-only field changes.
	 * Returns the changes that were applied, including whether a reconnect
	 * is required.
	 */
	setValues(sectionId: keyof Settings, values: Record<string, unknown>): SettingsChange[] {
		const section = SETTINGS_SCHEMA.find((s) => s.id === sectionId);
		if (!section) throw new Error(`Unknown settings section: ${String(sectionId)}`);
		const changes: SettingsChange[] = [];
		for (const [key, value] of Object.entries(values)) {
			if (value === undefined) continue;
			const path = `${sectionId}.${key}`;
			if (this.envPinned.has(path)) {
				throw new Error(`${key} is pinned by an environment variable and cannot be changed here.`);
			}
			const def = section.fields.find((f) => f.key === key);
			if (!def) throw new Error(`Unknown setting: ${path}`);
			if (def.readonly) throw new Error(`${key} is managed automatically and cannot be set directly.`);
			const error = validateSettingValue(sectionId, key, value);
			if (error) throw new Error(error);
			// eslint-disable-next-line @typescript-eslint/no-explicit-any
			const current = (this.data as any)[sectionId][key];
			if (deepEqual(current, value)) continue;
			changes.push({ section: sectionId, key, value, requiresReconnect: Boolean(def.requiresReconnect) });
		}
		if (changes.length === 0) return changes;

		for (const change of changes) {
			// eslint-disable-next-line @typescript-eslint/no-explicit-any
			(this.data as any)[change.section][change.key] = change.value;
		}
		// Persist the whole section (the data object is plain JSON).
		// eslint-disable-next-line @typescript-eslint/no-explicit-any
		this.store.setSetting(`section:${sectionId}`, (this.data as any)[sectionId]);
		for (const change of changes) {
			this.events.emit('settings:changed', change);
		}
		this.log.info('Settings updated', { section: String(sectionId), keys: changes.map((c) => c.key) });
		return changes;
	}

	/** Whether any applied-but-unapplied-on-connection changes need a reconnect. */
	static requiresReconnect(changes: SettingsChange[]): boolean {
		return changes.some((c) => c.requiresReconnect);
	}
}

function deepEqual(a: unknown, b: unknown): boolean {
	if (a === b) return true;
	if (typeof a === 'object' && typeof b === 'object' && a !== null && b !== null) {
		return JSON.stringify(a) === JSON.stringify(b);
	}
	return false;
}
