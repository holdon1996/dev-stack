import React from "react";

const features = [
  {
    title: "Bảng điều khiển tập trung",
    description: "Quản lý Apache, PHP, MySQL, Redis, Node và các service dự án trong một giao diện desktop thống nhất.",
  },
  {
    title: "Hiệu năng native trên Windows",
    description: "Tauri v2 + Rust backend giúp app nhẹ hơn, mở nhanh hơn và xử lý service ổn định hơn.",
  },
  {
    title: "Tối ưu cho workflow local",
    description: "Tạo site local, đổi runtime, đọc log, chỉnh port và xử lý quick config mà không phải nhớ quá nhiều lệnh.",
  },
];

const sections = [
  "Apache và PHP version switching cho nhiều dự án local",
  "MySQL management, query nhanh và theo dõi trạng thái dịch vụ",
  "Sites, virtual hosts, tunnel integrations và log viewer",
  "Cấu hình tập trung cho ports, startup, editor và update",
  "Nhờ AI Agent (Claude Code, Codex, Cursor) setup project từ link Git",
];

const agentSteps = [
  ["Bật một lần", "Vào Cài đặt, bật \u201cCho phép AI Agent điều khiển DevStack\u201d. Mặc định tắt."],
  ["Mở agent trong thư mục DevStack", "DevStack ghi sẵn file AGENTS.md ở thư mục cài, nên agent biết PHP, MySQL, Node nằm ở đâu và cần làm gì."],
  ["Gửi link Git của project", "Agent tự clone code, cài đúng phiên bản PHP / Node, bật dịch vụ, tạo database, cấu hình .env và domain."],
];

const agentPrompt = "Đọc C:\\devstack\\AGENTS.md, rồi setup project <link git> trên DevStack. Chạy được thì gửi tôi đường dẫn.";

function LandingPage() {
  return (
    <div className="min-h-screen bg-[radial-gradient(circle_at_top,_rgba(0,229,160,0.16),_transparent_35%),linear-gradient(180deg,#08110f_0%,#0b0f14_45%,#05070a_100%)] text-slate-100">
      <div className="mx-auto flex min-h-screen w-full max-w-7xl flex-col px-6 py-8 sm:px-10 lg:px-12">
        <header className="flex flex-col gap-5 border-b border-white/10 pb-6 sm:flex-row sm:items-center sm:justify-between">
          <div className="flex items-center gap-4">
            <div className="flex h-14 w-14 items-center justify-center rounded-2xl border border-emerald-400/30 bg-white/5 shadow-[0_0_1.875rem_rgba(0,229,160,0.18)]">
              <img src="./devstack-preview.png" alt="DevStack icon" className="h-10 w-10 rounded-[.625rem]" />
            </div>
            <div>
              <div className="font-mono text-xs uppercase tracking-[0.32em] text-emerald-300/80">DevStack</div>
              <div className="text-sm text-slate-300">Môi trường phát triển local trên Windows</div>
            </div>
          </div>
          <div className="flex flex-wrap gap-3">
            <a
              href="https://github.com/holdon1996/dev-stack/releases/latest"
              className="rounded-full border border-emerald-300/30 bg-emerald-300 px-5 py-2 text-sm font-semibold text-slate-950 transition hover:-translate-y-0.5 hover:bg-emerald-200"
            >
              Tải bản mới nhất
            </a>
            <a
              href="https://github.com/holdon1996/dev-stack"
              className="rounded-full border border-white/15 px-5 py-2 text-sm font-semibold text-slate-100 transition hover:-translate-y-0.5 hover:border-white/30 hover:bg-white/5"
            >
              Xem trên GitHub
            </a>
          </div>
        </header>

        <main className="flex-1 py-10 sm:py-14">
          <section className="grid gap-10 lg:grid-cols-[1.05fr_0.95fr] lg:items-center">
            <div>
              <div className="mb-4 inline-flex rounded-full border border-emerald-300/20 bg-emerald-300/10 px-3 py-1 font-mono text-xs uppercase tracking-[0.28em] text-emerald-200">
                Công cụ desktop cho local stack
              </div>
              <h1 className="max-w-3xl text-3xl font-semibold leading-[1.08] tracking-[-0.03em] text-white sm:text-4xl lg:text-5xl">
                Quản lý local stack trên Windows gọn hơn, nhanh hơn và đỡ rời rạc hơn.
              </h1>
              <p className="mt-5 max-w-2xl text-[15px] leading-8 text-slate-300 sm:text-[17px]">
                DevStack gom Apache, PHP, MySQL, Redis, tunnels và cấu hình dự án local vào một nơi, để bạn không phải ghép nhiều tool và sửa tay quá nhiều bước.
              </p>
              <div className="mt-8 flex flex-wrap gap-4">
                <a
                  href="https://github.com/holdon1996/dev-stack/releases/latest"
                  className="rounded-2xl border border-emerald-300/25 bg-emerald-300 px-6 py-3 font-semibold text-slate-950 shadow-[0_1.125rem_3.125rem_rgba(0,229,160,0.2)] transition hover:-translate-y-0.5 hover:bg-emerald-200"
                >
                  Tải bản phát hành mới nhất
                </a>
                <a
                  href="https://github.com/holdon1996/dev-stack#quick-start"
                  className="rounded-2xl border border-white/15 bg-white/5 px-6 py-3 font-semibold text-white transition hover:-translate-y-0.5 hover:border-white/30 hover:bg-white/10"
                >
                  Xem hướng dẫn cài đặt
                </a>
              </div>
            </div>

            <div className="relative">
              <div className="absolute inset-0 rounded-[2rem] bg-emerald-300/10 blur-3xl" />
              <div className="relative overflow-hidden rounded-[2rem] border border-white/10 bg-slate-950/70 p-6 shadow-[0_1.25rem_5rem_rgba(0,0,0,0.45)] backdrop-blur">
                <div className="mb-5 flex items-center gap-2">
                  <span className="h-3 w-3 rounded-full bg-rose-400" />
                  <span className="h-3 w-3 rounded-full bg-amber-300" />
                  <span className="h-3 w-3 rounded-full bg-emerald-400" />
                </div>
                <div className="space-y-4">
                  <div className="rounded-2xl border border-white/8 bg-white/5 p-4">
                    <div className="font-mono text-xs uppercase tracking-[0.24em] text-slate-400">Dịch vụ quản lý</div>
                    <div className="mt-3 flex flex-wrap gap-2">
                      {["Apache", "PHP", "MySQL", "Redis", "Node"].map((service) => (
                        <span
                          key={service}
                          className="rounded-full border border-emerald-300/20 bg-emerald-300/10 px-3 py-1 text-sm text-emerald-100"
                        >
                          {service}
                        </span>
                      ))}
                    </div>
                  </div>
                  <div className="grid gap-3 sm:grid-cols-2">
                    <div className="rounded-2xl border border-white/8 bg-white/5 p-4">
                      <div className="text-sm text-slate-400">Trọng tâm</div>
                      <div className="mt-2 text-xl font-semibold text-white">PHP local workflow</div>
                    </div>
                    <div className="rounded-2xl border border-white/8 bg-white/5 p-4">
                      <div className="text-sm text-slate-400">Nền tảng</div>
                      <div className="mt-2 text-xl font-semibold text-white">Tauri v2 + React</div>
                    </div>
                  </div>
                  <div className="rounded-2xl border border-white/8 bg-[linear-gradient(135deg,rgba(0,229,160,0.15),rgba(255,255,255,0.04))] p-4">
                    <div className="font-mono text-xs uppercase tracking-[0.24em] text-emerald-100/80">Vì sao hữu ích</div>
                    <p className="mt-3 text-sm leading-7 text-slate-200">
                      Khi local stack nằm trong một nơi duy nhất, việc đổi version, đọc log và sửa cấu hình bớt rời rạc hơn rất nhiều.
                    </p>
                  </div>
                </div>
              </div>
            </div>
          </section>

          <section className="mt-16 grid gap-5 md:grid-cols-3">
            {features.map((feature) => (
              <article
                key={feature.title}
                className="rounded-[1.75rem] border border-white/10 bg-white/5 p-6 backdrop-blur-sm transition hover:-translate-y-1 hover:border-emerald-300/30 hover:bg-white/[0.07]"
              >
                <h2 className="text-2xl font-semibold text-white">{feature.title}</h2>
                <p className="mt-4 text-sm leading-7 text-slate-300">{feature.description}</p>
              </article>
            ))}
          </section>

          <section className="mt-16 rounded-[2rem] border border-emerald-300/20 bg-[linear-gradient(135deg,rgba(0,229,160,0.10),rgba(255,255,255,0.03))] p-7 sm:p-9">
            <div className="inline-flex rounded-full border border-emerald-300/20 bg-emerald-300/10 px-3 py-1 font-mono text-xs uppercase tracking-[0.28em] text-emerald-200">
              Mới từ v1.0.33
            </div>
            <h2 className="mt-4 text-2xl font-semibold text-white sm:text-3xl">Setup project bằng AI Agent</h2>
            <p className="mt-3 max-w-3xl text-[15px] leading-8 text-slate-300">
              Không cần tự làm từng bước. Nhờ Claude Code, Codex hoặc Cursor setup project: agent đọc hướng dẫn DevStack để sẵn, tự cài và cấu hình. Bạn chỉ cần bấm xác nhận một lần.
            </p>
            <ol className="mt-7 grid gap-4 md:grid-cols-3">
              {agentSteps.map(([title, description], i) => (
                <li key={title} className="rounded-2xl border border-white/8 bg-slate-950/40 p-5">
                  <div className="flex h-7 w-7 items-center justify-center rounded-full bg-emerald-300/15 font-mono text-sm font-semibold text-emerald-200">{i + 1}</div>
                  <div className="mt-3 text-lg font-semibold text-white">{title}</div>
                  <p className="mt-2 text-sm leading-7 text-slate-300">{description}</p>
                </li>
              ))}
            </ol>
            <div className="mt-6 rounded-2xl border border-white/8 bg-[#05070a]/80 p-4">
              <div className="font-mono text-xs uppercase tracking-[0.24em] text-slate-400">Câu lệnh mẫu</div>
              <p className="mt-2 font-mono text-sm leading-7 text-emerald-100">{agentPrompt}</p>
            </div>
            <p className="mt-5 text-sm leading-7 text-slate-400">
              An toàn: agent chỉ điều khiển được DevStack khi bạn bật tùy chọn, chỉ từ chính máy này (127.0.0.1, token đổi mỗi lần mở app). Trước khi áp dụng domain và lệnh của project, DevStack luôn hỏi bạn xác nhận.
            </p>
          </section>

          <section className="mt-16 grid gap-6 lg:grid-cols-[0.95fr_1.05fr]">
            <div className="rounded-[2rem] border border-white/10 bg-[#0a1110]/80 p-7">
              <div className="font-mono text-xs uppercase tracking-[0.3em] text-emerald-200/80">Bạn có thể làm gì</div>
              <ul className="mt-6 space-y-4">
                {sections.map((item) => (
                  <li key={item} className="flex items-start gap-3 text-slate-200">
                    <span className="mt-2 h-2.5 w-2.5 rounded-full bg-emerald-300 shadow-[0_0_1.125rem_rgba(0,229,160,0.8)]" />
                    <span className="leading-7">{item}</span>
                  </li>
                ))}
              </ul>
            </div>

            <div className="rounded-[2rem] border border-white/10 bg-white/5 p-7">
              <div className="font-mono text-xs uppercase tracking-[0.3em] text-slate-400">Công nghệ sử dụng</div>
              <div className="mt-6 grid gap-4 sm:grid-cols-2">
                {[
                  ["Giao diện", "React 19 + Tailwind CSS"],
                  ["Desktop shell", "Tauri v2"],
                  ["Backend", "Rust commands + system integration"],
                  ["Phát hành", "GitHub Releases + updater support"],
                ].map(([label, value]) => (
                  <div key={label} className="rounded-2xl border border-white/8 bg-slate-950/40 p-4">
                    <div className="text-sm text-slate-400">{label}</div>
                    <div className="mt-2 text-lg font-semibold text-white">{value}</div>
                  </div>
                ))}
              </div>
              <div className="mt-6 rounded-2xl border border-amber-300/15 bg-amber-300/10 p-4 text-sm leading-7 text-amber-50">
                Hiện tại DevStack hướng đến Windows và tối ưu cho quy trình local development truyền thống của PHP stack.
              </div>
            </div>
          </section>
        </main>

        <footer className="flex flex-col gap-4 border-t border-white/10 pt-6 text-sm text-slate-400 sm:flex-row sm:items-center sm:justify-between">
          <div>DevStack là dự án mã nguồn mở và được phát hành qua GitHub Releases.</div>
          <div className="flex flex-wrap gap-4">
            <a href="https://github.com/holdon1996/dev-stack/issues" className="transition hover:text-white">
              Góp ý
            </a>
            <a href="https://github.com/holdon1996/dev-stack/releases" className="transition hover:text-white">
              Bản phát hành
            </a>
            <a href="https://github.com/holdon1996/dev-stack" className="transition hover:text-white">
              Repository
            </a>
          </div>
        </footer>
      </div>
    </div>
  );
}

export default LandingPage;
