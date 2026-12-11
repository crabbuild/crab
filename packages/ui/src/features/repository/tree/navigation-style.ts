export const fileTreeNavigationCSS = `
      [data-file-tree-virtualized-scroll] {
        overscroll-behavior: contain;
      }
      [data-type="item"][data-item-selected="true"]::after {
        background: var(--info);
        border-radius: 2px;
        content: "";
        inset-block: 4px;
        inset-inline-start: calc(-0.5 * var(--trees-padding-inline));
        position: absolute;
        width: 4px;
      }
      [data-type="item"][data-item-selected="true"] > [data-item-section="icon"] {
        color: var(--trees-fg-muted);
      }
      [data-type="item"][data-item-type="folder"] > [data-item-section="content"] {
        align-items: center;
        display: flex;
        gap: 8px;
      }
      [data-type="item"][data-item-type="folder"] > [data-item-section="content"]::before {
        background: var(--trees-icon-blue);
        content: "";
        flex: 0 0 16px;
        height: 16px;
        -webkit-mask: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'%3E%3Cpath d='M1.75 1A1.75 1.75 0 0 0 0 2.75v10.5C0 14.216.784 15 1.75 15h12.5A1.75 1.75 0 0 0 16 13.25v-8.5A1.75 1.75 0 0 0 14.25 3H7.5a.25.25 0 0 1-.2-.1l-.9-1.2C6.07 1.26 5.55 1 5 1H1.75Z'/%3E%3C/svg%3E") center / 16px 16px no-repeat;
        mask: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16'%3E%3Cpath d='M1.75 1A1.75 1.75 0 0 0 0 2.75v10.5C0 14.216.784 15 1.75 15h12.5A1.75 1.75 0 0 0 16 13.25v-8.5A1.75 1.75 0 0 0 14.25 3H7.5a.25.25 0 0 1-.2-.1l-.9-1.2C6.07 1.26 5.55 1 5 1H1.75Z'/%3E%3C/svg%3E") center / 16px 16px no-repeat;
        width: 16px;
      }
`;

export const hideTreeSearchCSS = `
      [data-file-tree-search-container] {
        display: none;
      }
`;
