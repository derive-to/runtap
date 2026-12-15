<script lang="ts" module>
	import { cn, type WithElementRef } from "./utils";
	import type { HTMLAnchorAttributes, HTMLButtonAttributes } from "svelte/elements";
	import { type VariantProps, tv } from "tailwind-variants/lite";

	export const buttonVariants = tv({
		base: "aria-invalid:ring-destructive/20 aria-invalid:border-destructive inline-flex w-fit max-w-full shrink-0 items-center justify-center gap-2 rounded-md text-sm font-medium whitespace-normal transition-[color,background-color,box-shadow,transform] duration-150 ease-out motion-safe:active:scale-[0.97] disabled:pointer-events-none disabled:opacity-50 aria-disabled:pointer-events-none aria-disabled:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&>svg:not([class*='size-'])]:size-4",
		variants: {
			variant: {
				default: "bg-primary text-primary-foreground hover:bg-primary/90 shadow-(--elevation-control)",
				destructive:
					"bg-destructive text-destructive-foreground hover:bg-destructive/90 shadow-(--elevation-control)",
				outline:
					"bg-card text-foreground hover:bg-accent hover:text-accent-foreground border shadow-(--elevation-control)",
				secondary: "bg-secondary text-secondary-foreground hover:bg-secondary/80",
				tab: "min-h-8 max-[761px]:min-h-11 pointer-coarse:min-h-11 flex-auto whitespace-nowrap rounded-md border border-transparent bg-transparent px-2.5 py-1 text-muted-foreground hover:text-foreground aria-pressed:bg-card aria-pressed:text-foreground aria-pressed:shadow-(--elevation-control) aria-[current=page]:bg-card aria-[current=page]:text-foreground aria-[current=page]:shadow-(--elevation-control) motion-safe:active:scale-100",
				ghost: "bg-transparent shadow-none hover:bg-accent hover:text-accent-foreground",
				link: "text-primary underline-offset-4 hover:underline motion-safe:active:scale-100",
			},
			size: {
				compact: "px-3 max-sm:px-2 max-sm:text-[13px] max-[380px]:px-1 max-[380px]:text-xs",
				default: "min-h-(--control) px-3 py-1.5 has-[>svg]:px-3",
				sm: "min-h-(--control) gap-1.5 rounded-md px-3 has-[>svg]:px-2.5",
				lg: "h-10 rounded-md px-6 has-[>svg]:px-4",
				icon: "size-(--control) p-0",
				"icon-sm": "size-8",
				"icon-lg": "size-10",
			},
		},
		defaultVariants: {
			variant: "default",
			size: "default",
		},
	});

	export type ButtonVariant = VariantProps<typeof buttonVariants>["variant"];
	export type ButtonSize = VariantProps<typeof buttonVariants>["size"];

	export type ButtonProps = WithElementRef<HTMLButtonAttributes> &
		WithElementRef<HTMLAnchorAttributes> & {
			variant?: ButtonVariant;
			size?: ButtonSize;
		};
</script>

<script lang="ts">
	let {
		class: className,
		variant = "default",
		size = "default",
		ref = $bindable(),
		href = undefined,
		type = "button",
		disabled,
		children,
		...restProps
	}: ButtonProps = $props();
</script>

{#if href}
	<a
		bind:this={ref}
		data-slot="button"
		class={cn(buttonVariants({ variant, size }), className)}
		href={disabled ? undefined : href}
		aria-disabled={disabled}
		role={disabled ? "link" : undefined}
		tabindex={disabled ? -1 : undefined}
		{...restProps}
	>
		{@render children?.()}
	</a>
{:else}
	<button
		bind:this={ref}
		data-slot="button"
		class={cn(buttonVariants({ variant, size }), className)}
		{type}
		{disabled}
		{...restProps}
	>
		{@render children?.()}
	</button>
{/if}
