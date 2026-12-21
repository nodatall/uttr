import type { NextConfig } from "next";
import path from "node:path";

const nextConfig: NextConfig = {
  output: "standalone",
  async headers() {
    return ["/", "/account", "/claim", "/cancel"].map((source) => ({
      source,
      headers: [{ key: "Accept-CH", value: "Sec-CH-UA-Arch" }],
    }));
  },
  turbopack: {
    root: path.join(__dirname),
  },
};

export default nextConfig;
