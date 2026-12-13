<script lang="ts">
  import UpdateButton from "$lib/components/ui/UpdateButton.svelte";

  let { disabled, onclick }: { disabled: boolean; onclick: () => void } = $props();
</script>

<button type="button" data-testid="update-parking">parking</button>
<UpdateButton look="ready" {disabled} tooltip="Update text" testid="update-button" {onclick} />
