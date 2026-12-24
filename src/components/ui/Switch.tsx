import React from 'react';

export interface SwitchProps extends Omit<React.ButtonHTMLAttributes<HTMLButtonElement>, 'onChange'> {
  checked: boolean;
  onChange: (checked: boolean) => void;
}

/** Accessible on/off toggle in the accent color, larger where it is used with a finger. */
export default function Switch({ checked, onChange, className = '', disabled, ...props }: SwitchProps) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={`relative inline-flex h-5 w-9 max-md:h-7 max-md:w-12 max-md:after:absolute max-md:after:-inset-2 max-md:after:content-[''] shrink-0 items-center rounded-full transition-colors duration-150 disabled:cursor-not-allowed disabled:opacity-50 ${checked ? 'bg-accent' : 'bg-deepseek-borderStrong'} ${className}`}
      {...props}
    >
      <span className={`inline-block h-4 w-4 max-md:h-6 max-md:w-6 rounded-full bg-white shadow-xs transition-transform duration-150 ${checked ? 'translate-x-[18px] max-md:translate-x-[22px]' : 'translate-x-0.5'}`} />
    </button>
  );
}
