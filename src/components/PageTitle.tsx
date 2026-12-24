import { createContext, useContext, type ReactNode } from 'react';
import { createPortal } from 'react-dom';

/** On phones, the place between the two sidebar buttons where a page shows its title. */
export const TitleBarSlot = createContext<HTMLElement | null>(null);

/** Shows its content in the phone title bar, and `fallback` where there is none. */
export function InTitleBar({ children, fallback = null }: { children: ReactNode; fallback?: ReactNode }) {
  const slot = useContext(TitleBarSlot);
  return slot ? createPortal(children, slot) : <>{fallback}</>;
}

/** The heading of a page. On phones it is in the title bar and not repeated in the page. */
export default function PageTitle({ children, as: Heading = 'h1', className = 'page-title' }: {
  children: ReactNode; as?: 'h1' | 'h2'; className?: string;
}) {
  return <InTitleBar fallback={<Heading className={className}>{children}</Heading>}>
    <h1 className="truncate text-[17px] font-semibold text-deepseek-text">{children}</h1>
  </InTitleBar>;
}
