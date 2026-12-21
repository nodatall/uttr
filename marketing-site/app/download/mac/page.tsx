import { SiteNav } from "@/components/site-nav";

export default function MacDownloadPage() {
  return (
    <div className="min-h-screen bg-cosmic-950 text-cosmic-50">
      <SiteNav sectionLinks="home" />
      <main className="mx-auto flex min-h-[75vh] w-full max-w-3xl flex-col justify-center px-6 py-12">
        <div className="section-shell rounded-3xl p-7 md:p-10">
          <p className="font-mono text-xs tracking-[0.2em] text-galaxy-blue uppercase">
            Uttr for macOS
          </p>
          <h1 className="mt-4 text-4xl font-semibold tracking-tight md:text-5xl">
            Which Mac do you have?
          </h1>
          <p className="mt-4 leading-relaxed text-cosmic-200">
            Open the Apple menu and choose <strong>About This Mac</strong>. Look
            for the chip or processor name.
          </p>
          <div className="mt-8 grid gap-4 sm:grid-cols-2">
            <a
              href="/download?arch=apple-silicon"
              className="rounded-2xl border border-white/25 bg-white/5 p-5 transition hover:border-galaxy-blue hover:bg-white/10"
            >
              <span className="block text-lg font-semibold text-white">
                Apple Silicon
              </span>
              <span className="mt-1 block text-sm text-cosmic-200">
                Chip starts with Apple M
              </span>
              <span className="mt-5 block text-sm font-semibold text-galaxy-blue">
                Download for Apple Silicon ↓
              </span>
            </a>
            <a
              href="/download?arch=intel"
              className="rounded-2xl border border-white/25 bg-white/5 p-5 transition hover:border-galaxy-blue hover:bg-white/10"
            >
              <span className="block text-lg font-semibold text-white">
                Intel
              </span>
              <span className="mt-1 block text-sm text-cosmic-200">
                Processor includes Intel
              </span>
              <span className="mt-5 block text-sm font-semibold text-galaxy-blue">
                Download for Intel ↓
              </span>
            </a>
          </div>
        </div>
      </main>
    </div>
  );
}
