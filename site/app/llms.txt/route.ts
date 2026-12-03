import { docsLlms } from "@/lib/source";

export const dynamic = "force-static";

export async function GET() {
  return (await docsLlms.serve("/llms.txt")) ?? new Response(null, { status: 404 });
}
