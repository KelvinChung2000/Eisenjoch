module \$flip_flop #(
	parameter START = 0, FALLING = 0
) (
	input ASYNC, RESET,
	input CLK, EN, RST, D,
	output Q
);
	wire clock = FALLING ? ~CLK : CLK;
	reg synchronous = START, asynchronous = START;
	always @(posedge clock)
		if (RST) synchronous <= RESET;
		else if (EN) synchronous <= D;
	always @(posedge clock or posedge RST)
		if (RST) asynchronous <= RESET;
		else if (EN) asynchronous <= D;
	assign Q = ASYNC ? asynchronous : synchronous;
endmodule
