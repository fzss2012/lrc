/** 每个远端目标保留一份草稿。回执只处理取出的那段文字，不修改后续输入。 */
export class StreamDraft {
  text: string = '';
  recovery: string = '';

  take(): string {
    if (this.recovery.length > 0) {
      return '';
    }
    const submitted = this.text;
    this.text = '';
    return submitted;
  }

  failed(submitted: string, composing: boolean): void {
    if (!composing && this.text.length === 0) {
      this.text = submitted;
    } else {
      // 不打断输入法组词，也不把可能已经投送的文字自动并入下一次提交。
      this.recovery = submitted;
    }
  }

  restore(): void {
    this.text = this.recovery + this.text;
    this.recovery = '';
  }
}
