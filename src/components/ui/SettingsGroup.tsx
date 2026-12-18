import React from "react";

interface SettingsGroupProps {
  title?: string;
  description?: string;
  children: React.ReactNode;
}

export const SettingsGroup: React.FC<SettingsGroupProps> = ({
  title,
  description,
  children,
}) => {
  return (
    <div className="space-y-3">
      {title && (
        <div className="px-1">
          <h2 className="section-title">{title}</h2>
          {description && (
            <p className="mt-1 max-w-2xl text-xs text-mid-gray">
              {description}
            </p>
          )}
        </div>
      )}
      <div className="settings-rows divide-y divide-(--rule) border-y border-(--rule)">
        {children}
      </div>
    </div>
  );
};
