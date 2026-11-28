import { Alignment } from "@seelen-ui/types";
import { Mutex } from "../../../utils/async.ts";
import { adjustPositionByPlacement, fitIntoMonitor } from "../positioning.ts";
import { Widget_2 } from "./2_triggering.ts";

export class OptimisiticFrame {
  x: number = 0;
  y: number = 0;
  width: number = 0;
  height: number = 0;

  init(widget: Widget_2): void {
    const { x, y, width, height } = widget.frame;

    this.width = width;
    this.height = height;
    this.x = x;
    this.y = y;

    widget.onResized((e) => {
      OPTIMISTIC_FRAME.runExclusive((ref) => {
        ref.width = e.width;
        ref.height = e.height;
      });
    });

    widget.onMoved((e) => {
      OPTIMISTIC_FRAME.runExclusive((ref) => {
        ref.x = e.x;
        ref.y = e.y;
      });
    });
  }
}

export const OPTIMISTIC_FRAME = new Mutex(new OptimisiticFrame());

interface AutoSizerState {
  enabled: boolean;
  /** From which side the widget will grow */
  originX?: Alignment | null;
  /** From which side the widget will grow */
  originY?: Alignment | null;
  /**
   * The point the last trigger anchored the widget to (`desiredPosition`). While set, every
   * resize is placed from this point instead of from the current frame: the frame is updated by
   * asynchronous moved/resized events, and a late one (from the previous anchor, when the popup is
   * re-triggered quickly) would otherwise shift the popup away from its anchor.
   */
  anchor?: { x: number; y: number } | null;
  element: HTMLElement;
  fitOnScreen: boolean;
}

export class Widget_3 extends Widget_2 {
  protected autoSize: AutoSizerState = {
    enabled: false,
    element: document.body,
    fitOnScreen: true,
  };

  constructor() {
    super();
    this.executeAutoSize = this.executeAutoSize.bind(this);
  }

  protected setupAutoSizer(element: HTMLElement, fitOnScreen: boolean): void {
    this.autoSize = { ...this.autoSize, element, fitOnScreen, enabled: true };

    // Disable resizing by the user
    this.window.setResizable(false);

    this.onTrigger(({ alignX, alignY, desiredPosition }) => {
      OPTIMISTIC_FRAME.runExclusive(() => {
        this.autoSize.originX = alignX;
        this.autoSize.originY = alignY;
        this.autoSize.anchor = desiredPosition ? { x: desiredPosition.x, y: desiredPosition.y } : null;
      });
    });

    const observer = new ResizeObserver(this.executeAutoSize);
    observer.observe(element, {
      box: "border-box",
    });
  }

  protected async executeAutoSize(): Promise<void> {
    const guard = await OPTIMISTIC_FRAME.acquire();
    const { x, y, width, height } = guard.value;

    let frame = {
      x,
      y,
      width: Math.ceil(this.autoSize.element.scrollWidth * globalThis.window.devicePixelRatio),
      height: Math.ceil(this.autoSize.element.scrollHeight * globalThis.window.devicePixelRatio),
    };

    // Anchored (a popup triggered at a point): place the new size from the anchor itself.
    const anchor = this.autoSize.anchor;
    if (anchor) {
      const placed = adjustPositionByPlacement({
        frame: { x: anchor.x, y: anchor.y, width: frame.width, height: frame.height },
        originX: this.autoSize.originX,
        originY: this.autoSize.originY,
      });
      if (placed.x === x && placed.y === y && placed.width === width && placed.height === height) {
        guard.release();
        return;
      }
      try {
        await this.__unsafe_setSelfPosition(
          {
            left: placed.x,
            top: placed.y,
            right: placed.x + placed.width,
            bottom: placed.y + placed.height,
          },
          guard.value,
        );
      } finally {
        guard.release();
      }
      return;
    }

    const widthDiff = frame.width - width;
    const heightDiff = frame.height - height;

    // Only update if the difference is more than 1px (avoid infinite loops from decimal differences)
    if (widthDiff === 0 && heightDiff === 0) {
      guard.release();
      return;
    }

    if (this.autoSize.originX === Alignment.Center) {
      frame.x -= widthDiff / 2;
    } else if (this.autoSize.originX === Alignment.End) {
      frame.x -= widthDiff;
    }

    if (this.autoSize.originY === Alignment.Center) {
      frame.y -= heightDiff / 2;
    } else if (this.autoSize.originY === Alignment.End) {
      frame.y -= heightDiff;
    }

    if (this.autoSize.fitOnScreen) {
      frame = fitIntoMonitor(frame);
    }

    try {
      await this.__unsafe_setSelfPosition(
        {
          left: frame.x,
          top: frame.y,
          right: frame.x + frame.width,
          bottom: frame.y + frame.height,
        },
        guard.value,
      );
    } finally {
      guard.release();
    }
  }
}
