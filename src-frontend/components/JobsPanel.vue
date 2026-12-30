<script setup lang="ts">
import { NEmpty, NTable, NTag } from 'naive-ui';
import {
	jobProgressBarClass,
	jobReasonText,
	jobStatusLabel,
	jobTagType,
} from '../composables/deviceDisplay';
import type { JobRow } from '../types';

defineProps<{
	jobs: JobRow[];
}>();
</script>

<template>
	<section class="flex min-h-0 flex-1 flex-col bg-white" aria-label="打印任务">
		<div v-if="jobs.length" class="box-border flex min-h-0 flex-1 flex-col overflow-y-auto p-5">
			<div class="mb-3 flex items-center justify-between">
				<span class="text-xs font-medium text-neutral-500">任务队列</span>
				<span class="text-xs text-neutral-400 tabular-nums">共 {{ jobs.length }} 条</span>
			</div>
			<div
				class="box-border overflow-hidden rounded-xl border border-solid border-neutral-200/85"
			>
				<n-table size="small" :bordered="false" :single-line="true" class="table-fixed">
					<thead>
						<tr>
							<th scope="col" class="w-16">编号</th>
							<th scope="col" class="w-48">打印机</th>
							<th scope="col" class="w-16">页数</th>
							<th scope="col" class="w-32">进度</th>
							<th scope="col" class="w-20">状态</th>
							<th scope="col">原因</th>
						</tr>
					</thead>
					<tbody>
						<tr v-for="job in jobs" :key="job.id">
							<td class="font-mono text-xs text-neutral-400 tabular-nums">
								#{{ job.id }}
							</td>
							<td>
								<div
									class="whitespace-normal break-words font-medium leading-snug text-neutral-800"
								>
									{{ job.printer ?? '—' }}
								</div>
							</td>
							<td class="text-xs text-neutral-600 tabular-nums">
								{{ job.pages !== null ? `${job.pages} 页` : '—' }}
							</td>
							<td>
								<div v-if="job.progress !== null" class="flex items-center gap-2">
									<div
										class="h-1.5 flex-1 overflow-hidden rounded-full bg-neutral-200/80"
									>
										<div
											class="h-full rounded-full transition-all"
											:class="jobProgressBarClass(job.state)"
											:style="{
												width: `${Math.max(0, Math.min(100, job.progress))}%`,
											}"
										/>
									</div>
									<span
										class="w-8 shrink-0 text-right font-mono text-[11px] text-neutral-500 tabular-nums"
									>
										{{ job.progress }}%
									</span>
								</div>
								<span v-else class="text-xs text-neutral-400">—</span>
							</td>
							<td>
								<n-tag size="small" :bordered="false" :type="jobTagType(job.state)">
									{{ jobStatusLabel(job) }}
								</n-tag>
							</td>
							<td>
								<div
									class="whitespace-normal break-words text-xs leading-snug"
									:class="
										job.state === 'Aborted'
											? 'text-red-600'
											: 'text-neutral-500'
									"
								>
									{{ jobReasonText(job) }}
								</div>
							</td>
						</tr>
					</tbody>
				</n-table>
			</div>
		</div>

		<div v-else class="flex flex-1 items-center justify-center p-6">
			<n-empty description="暂无打印任务" />
		</div>
	</section>
</template>
