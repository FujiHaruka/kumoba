import { docsLlms } from "@/lib/source";

export const dynamic = "force-static";
export const dynamicParams = false;

function langOf(path: string[]): "en" | "ja" {
  return path[0] === "ja" ? "ja" : "en";
}

export async function GET(_request: Request, { params }: RouteContext<"/llms.mdx/[...path]">) {
  const { path } = await params;
  return (await docsLlms.serve(`/${path.join("/")}`, langOf(path))) ?? new Response(null, { status: 404 });
}

export async function generateStaticParams() {
  const files = [...(await docsLlms.files("en")), ...(await docsLlms.files("ja"))];
  return files.filter((file) => file.endsWith(".md")).map((file) => ({ path: decodeURI(file).slice(1).split("/") }));
}
