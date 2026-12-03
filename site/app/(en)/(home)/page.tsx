import { HomePage, homeMetadata } from "@/components/site/home-page";

export const metadata = homeMetadata("en");

export default function Page() {
  return <HomePage lang="en" />;
}
