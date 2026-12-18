import { KeyboardSensor, type KeyboardSensorProps } from "@dnd-kit/core";

// The board navigates between stages rather than moving in pixel increments.
// Listen during activation so an immediate arrow or cancel cannot be lost
// while the default sensor is waiting to attach its document listener.
export class PipelineKeyboardSensor {
  static activators = KeyboardSensor.activators;
  autoScrollEnabled = false;

  constructor(private readonly props: KeyboardSensorProps) {
    const node = props.activeNode.node.current;
    this.document = node?.ownerDocument ?? document;
    this.origin = node?.getBoundingClientRect();
    this.document.addEventListener("keydown", this.keyDown, true);
    this.document.addEventListener("visibilitychange", this.cancel);
    this.document.defaultView?.addEventListener("resize", this.cancel);
    props.onStart({ x: 0, y: 0 });
  }

  private readonly document: Document;
  private readonly origin: DOMRect | undefined;

  private keyDown = (event: KeyboardEvent) => {
    if (event === this.props.event) return;
    const { keyboardCodes, coordinateGetter } = this.props.options;
    if (keyboardCodes?.cancel.includes(event.code)) {
      event.preventDefault();
      this.cancel();
    } else if (keyboardCodes?.end.includes(event.code)) {
      event.preventDefault();
      this.detach();
      this.props.onEnd();
    } else if (event.code.startsWith("Arrow")) {
      event.preventDefault();
      const context = this.props.context.current;
      const rect = context.collisionRect ?? this.origin;
      if (!rect || !this.origin) return;
      const target = coordinateGetter?.(event, {
        active: this.props.active,
        context: { ...context, collisionRect: rect },
        currentCoordinates: { x: rect.left, y: rect.top },
      });
      if (target) {
        this.props.onMove({ x: target.x - this.origin.left, y: target.y - this.origin.top });
      }
    }
  };

  private cancel = () => {
    this.detach();
    this.props.onCancel();
  };

  private detach() {
    this.document.removeEventListener("keydown", this.keyDown, true);
    this.document.removeEventListener("visibilitychange", this.cancel);
    this.document.defaultView?.removeEventListener("resize", this.cancel);
  }
}
