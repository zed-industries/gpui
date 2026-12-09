import { PreviewCard } from "@base-ui/react/preview-card";
import CompactLink from "@/components/CompactLink";
import PlatformIcon from "./PlatformIcon";

const platforms = [
  {
    id: "macos",
    name: "macOS",
    backend: "Metal",
    app: "Sonora",
    // https://sonorahq.org/
    screenshot: "/platforms/macos.webp",
  },
  {
    id: "windows",
    name: "Windows",
    backend: "DirectX 11",
    app: "OpenLogi",
    // https://github.com/AprilNEA/OpenLogi/pull/93
    screenshot: "/platforms/windows.webp",
  },
  {
    id: "linux",
    name: "Linux",
    backend: "wgpu on X11 or Wayland",
    app: "GitComet",
    // https://gitcomet.dev/features/
    screenshot: "/platforms/linux.webp",
  },
  {
    id: "web",
    name: "Web",
    backend: "wgpu in WebAssembly",
    app: "Delta",
    // Web illustration from https://delta.dev/
    screenshot: "/platforms/web.webp",
  },
] as const;

type Platform = (typeof platforms)[number];

export default function Platforms() {
  return (
    <div className="mt-6 flex flex-wrap items-center gap-x-3 gap-y-1.5 text-sm">
      <span className="text-neutral-600 dark:text-neutral-400">Runs on</span>
      <PreviewCard.Root<Platform>>
        {({ payload }) => (
          <>
            <ul
              aria-label="Supported platforms"
              className="grid grid-cols-2 gap-1.5 min-[23rem]:flex min-[23rem]:flex-wrap"
            >
              {platforms.map((platform) => (
                <li key={platform.id}>
                  <PreviewCard.Trigger
                    href={`/docs/platforms/${platform.id}/`}
                    payload={platform}
                    delay={250}
                    render={
                      <CompactLink className="w-full data-popup-open:border-neutral-500 data-popup-open:bg-neutral-100 dark:data-popup-open:bg-neutral-800" />
                    }
                  >
                    <PlatformIcon name={platform.id} />
                    {platform.name}
                  </PreviewCard.Trigger>
                </li>
              ))}
              <li className="col-span-2 inline-flex min-h-8 items-center gap-1.5 justify-self-start rounded-sm border border-dashed px-2 text-xs text-neutral-600 dark:text-neutral-400">
                <PlatformIcon name="ios" />
                iOS (experimental)
              </li>
            </ul>
            <PreviewCard.Portal>
              <PreviewCard.Positioner
                sideOffset={8}
                collisionPadding={12}
                className="z-20"
              >
                <PreviewCard.Popup className="w-96 max-w-[var(--available-width)] overflow-hidden rounded-lg border bg-white shadow-xl dark:bg-neutral-900">
                  {payload && (
                    <>
                      <img
                        src={payload.screenshot}
                        alt=""
                        decoding="async"
                        className="aspect-video w-full bg-neutral-100 object-contain dark:bg-neutral-950"
                      />
                      <div className="border-t px-3 py-2 text-sm">
                        <p>
                          {payload.app}{" "}
                          <span className="opacity-80">rendered via</span>{" "}
                          {payload.backend}
                        </p>
                      </div>
                    </>
                  )}
                </PreviewCard.Popup>
              </PreviewCard.Positioner>
            </PreviewCard.Portal>
          </>
        )}
      </PreviewCard.Root>
    </div>
  );
}
