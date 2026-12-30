<script setup lang="ts">
import { NButton } from 'naive-ui';
import type { ActivePage } from '../types';

defineProps<{
	activePage: ActivePage;
	activeJobCount: number;
	ready: boolean;
	refreshing: boolean;
}>();

const emit = defineEmits<{
	'update:activePage': [page: ActivePage];
	refresh: [];
}>();
</script>

<template>
	<header
		class="box-border flex shrink-0 items-center justify-between gap-4 border-0 border-b border-solid border-neutral-200/90 bg-white px-5 py-2.5"
	>
		<div class="flex items-center gap-4">
			<strong class="text-[15px] font-semibold tracking-tight text-neutral-900">
				MijiaIPP
			</strong>

			<nav
				class="box-border inline-flex items-center gap-0.5 rounded-lg border border-solid border-neutral-200/75 bg-neutral-100 p-0.5"
				aria-label="页面"
			>
				<button
					type="button"
					:aria-pressed="activePage === 'printers'"
					class="box-border cursor-pointer rounded-md border border-solid px-3 py-1 font-sans text-xs font-medium transition-colors focus-visible:outline-2 focus-visible:outline-blue-600"
					:class="
						activePage === 'printers'
							? 'border-neutral-200/90 bg-white text-neutral-900 shadow-xs'
							: 'border-transparent bg-transparent text-neutral-500 hover:text-neutral-800'
					"
					@click="emit('update:activePage', 'printers')"
				>
					打印机
				</button>
				<button
					type="button"
					:aria-pressed="activePage === 'jobs'"
					class="box-border inline-flex cursor-pointer items-center gap-1.5 rounded-md border border-solid px-3 py-1 font-sans text-xs font-medium transition-colors focus-visible:outline-2 focus-visible:outline-blue-600"
					:class="
						activePage === 'jobs'
							? 'border-neutral-200/90 bg-white text-neutral-900 shadow-xs'
							: 'border-transparent bg-transparent text-neutral-500 hover:text-neutral-800'
					"
					@click="emit('update:activePage', 'jobs')"
				>
					<span>打印任务</span>
					<span
						v-if="activeJobCount > 0"
						class="inline-flex min-w-4 items-center justify-center rounded-full bg-blue-600 px-1.5 py-0.25 text-[10px] font-semibold text-white tabular-nums"
					>
						{{ activeJobCount }}
					</span>
				</button>
			</nav>
		</div>

		<n-button
			v-if="activePage === 'printers'"
			size="small"
			secondary
			:loading="refreshing"
			:disabled="refreshing || !ready"
			@click="emit('refresh')"
		>
			{{ refreshing ? '正在刷新' : '刷新设备' }}
		</n-button>
	</header>
</template>
