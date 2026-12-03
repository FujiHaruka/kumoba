import { HomePage, homeMetadata } from "@/components/site/home-page";

export const metadata = homeMetadata("ja");

export default function Page() {
  return <HomePage lang="ja" />;
}
