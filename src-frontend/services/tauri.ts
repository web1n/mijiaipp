import { invoke } from '@tauri-apps/api/core';
import type { DiscoverySnapshot } from '../types';

type CommandMap = {
	discovery_snapshot: { args: undefined; result: DiscoverySnapshot };
	refresh_devices: { args: undefined; result: void };
};

type CommandArgs<K extends keyof CommandMap> = CommandMap[K]['args'] extends undefined
	? []
	: [args: CommandMap[K]['args']];
type CommandResult<K extends keyof CommandMap> = CommandMap[K]['result'];

export type TauriCommandName = keyof CommandMap;

export function isTauriRuntime(): boolean {
	return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export function invokeTauri<K extends keyof CommandMap>(
	command: K,
	...args: CommandArgs<K>
): Promise<CommandResult<K>> {
	if (!isTauriRuntime()) {
		return Promise.reject(new Error('Tauri runtime is not available'));
	}
	return invoke<CommandResult<K>>(command, args[0] as Record<string, unknown> | undefined);
}
