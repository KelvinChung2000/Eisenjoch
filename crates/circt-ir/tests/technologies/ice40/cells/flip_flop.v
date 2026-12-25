module \$flip_flop #(
	parameter FALLING = 0
) (
	input RESET, ASYNC,
	input CLK, EN, RST, D,
	output Q
);
	wire clock = FALLING ? ~CLK : CLK;
	reg synchronous = 0, asynchronous = 0;
	always @(posedge clock)
		if (EN)
			if (RST) synchronous <= RESET;
			else synchronous <= D;
	always @(posedge clock or posedge RST)
		if (RST) asynchronous <= RESET;
		else if (EN) asynchronous <= D;
	assign Q = ASYNC ? asynchronous : synchronous;
endmodule
