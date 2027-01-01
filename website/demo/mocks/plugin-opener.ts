import { demoNotice } from '../backend'
export async function openUrl(..._args: unknown[]) {
  demoNotice(
    'External links and account connections are disabled in this demo. Explore the real project using the website GitHub link.',
  )
}
