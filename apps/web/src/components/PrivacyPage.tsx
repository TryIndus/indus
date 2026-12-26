import { useEffect, type ReactNode } from 'react'

const CONTACT = 'support@tryindus.ca'

function Section({ title, children }: { title: string; children: ReactNode }) {
  return <section className="mt-10"><h2 className="text-lg font-semibold">{title}</h2><div className="mt-3 space-y-3 text-sm leading-7 text-muted-foreground">{children}</div></section>
}

/** Google requires this page, on this domain and linked from the home page. Keep it true to what the services store and send. */
export function PrivacyPage() {
  useEffect(() => { const previous = document.title; document.title = 'Privacy policy · Indus'; return () => { document.title = previous } }, [])
  const contact = <a href={`mailto:${CONTACT}`} className="text-primary underline underline-offset-4">{CONTACT}</a>
  return <div className="min-h-screen">
    <header className="border-b border-border/60"><nav aria-label="Main navigation" className="mx-auto flex h-18 max-w-3xl items-center justify-between px-5"><a href="/" className="brand-link"><img src="/logo.svg" alt="" />Indus</a><a href="/auth" className="text-sm text-muted-foreground hover:text-foreground">Sign in</a></nav></header>
    <main className="mx-auto max-w-3xl px-5 py-14">
      <h1 className="font-display text-5xl font-medium tracking-[-0.035em]">Privacy policy</h1>
      <p className="muted mt-4 text-sm">Last updated December 23, 2026</p>
      <p className="mt-8 leading-7">Indus is a research tool for stocks and crypto at tryindus.ca. This page explains what it collects, why, and who else handles it.</p>

      <Section title="What we collect">
        <ul className="list-disc space-y-2 pl-5">
          <li><strong className="text-foreground">Your account:</strong> your name and email address. If you use a password, our sign-in provider, Amazon Cognito, handles it. Indus does not store it.</li>
          <li><strong className="text-foreground">What you save:</strong> favorites, portfolios and their positions, and reports, including any focus you write for a report.</li>
          <li><strong className="text-foreground">What you ask:</strong> the questions you send to the AI features and the answers they return.</li>
          <li><strong className="text-foreground">Usage records:</strong> how often you use the AI features, the changes you make in your account, and server logs, which include IP addresses.</li>
        </ul>
      </Section>

      <Section title="If you sign in with Google">
        <p>Google sends us your name, your email address, whether that address is verified, an account identifier, and basic profile details such as a link to your picture. We ask for nothing else, so Indus cannot see your Gmail, contacts, or files.</p>
        <p>We use this information only to create your account, sign you in, and show your name and email in the app. We do not sell it, use it for advertising, or send it to the AI features.</p>
      </Section>

      <Section title="How we use your information">
        <p>We use it to run the features you ask for, keep accounts secure, enforce usage limits, fix problems, and send account emails such as verification codes. Indus has no advertising, and we do not sell your information.</p>
      </Section>

      <Section title="Who else handles it">
        <ul className="list-disc space-y-2 pl-5">
          <li><strong className="text-foreground">Amazon Web Services</strong> hosts Indus, stores its data, and runs sign-in.</li>
          <li><strong className="text-foreground">Google</strong> provides the Gemini models behind the AI features. It receives your questions, the company data they are about, and, when you include a portfolio, its name and positions. We do not add your account name or email.</li>
          <li><strong className="text-foreground">Yahoo Finance and Alpaca</strong> supply market data. They receive the symbols and search terms being looked up, not who asked.</li>
        </ul>
        <p>We may also share information if the law requires it.</p>
      </Section>

      <Section title="What stays in your browser">
        <p>Indus keeps your sign-in session in your browser's storage so you stay signed in. Signing in with Google also uses cookies set by Google and Amazon Cognito. Indus uses no advertising or analytics cookies.</p>
      </Section>

      <Section title="Keeping and deleting your information">
        <p>We keep your information while you have an account. You can remove favorites in the app. To delete your account and everything stored with it, or to get a copy of your information, email {contact}. Copies in backups and logs can remain for a limited time afterward.</p>
      </Section>

      <Section title="Changes and questions">
        <p>If this policy changes, we will update this page and the date at the top. For any question about your privacy, email {contact}.</p>
      </Section>
    </main>
  </div>
}
